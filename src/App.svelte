<script lang="ts">
  import { onMount } from "svelte";
  import SidebarNav, { type Screen } from "./components/SidebarNav.svelte";
  import ConnectionsView from "./components/ConnectionsView.svelte";
  import BrowserView from "./components/BrowserView.svelte";
  import QueryView from "./components/QueryView.svelte";
  import AppearanceView from "./components/AppearanceView.svelte";
  import { api } from "./lib/api";
  import {
    applyAppearanceToDocument,
    cloneAppearance,
    defaultAppearanceSettings,
    resolveThemeMode,
  } from "./lib/theme";
  import { templateContextFromEntity } from "./lib/templates";
  import {
    ENGINE_META,
    formatDbError,
    type ActiveConnection,
    type AppInfo,
    type AppearanceSettings,
    type EntityRef,
    type ProfileSummary,
  } from "./lib/types";

  let activeScreen = $state<Screen>("connections");
  let appInfo = $state<AppInfo | null>(null);
  let profiles = $state<ProfileSummary[]>([]);
  let connections = $state<ActiveConnection[]>([]);
  let activeConnectionId = $state<string | null>(null);

  let profilesPath = $state("%APPDATA%\\DatabaseBrowser\\profiles.json");
  let appearancePath = $state("%APPDATA%\\DatabaseBrowser\\appearance.json");

  let appearance = $state<AppearanceSettings>(defaultAppearanceSettings());
  let systemPrefersDark = $state(true);

  let queryContextEntity = $state<EntityRef | null>(null);
  let queryContextFirstCol = $state<string | undefined>(undefined);
  let pendingInitialQuery = $state<string | null>(null);
  let lastConnectionId = $state<string | null>(null);
  let globalError = $state<string | null>(null);

  let activeConnection = $derived(
    connections.find((c) => c.connection_id === activeConnectionId) ?? null,
  );

  let resolvedMode = $derived(resolveThemeMode(appearance.mode, systemPrefersDark));

  $effect(() => {
    applyAppearanceToDocument(appearance, systemPrefersDark);
  });

  $effect(() => {
    if (activeConnectionId !== lastConnectionId) {
      lastConnectionId = activeConnectionId;
      queryContextEntity = null;
      queryContextFirstCol = undefined;
    }
  });

  onMount(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    systemPrefersDark = mq.matches;
    const onSchemeChange = (e: MediaQueryListEvent) => {
      systemPrefersDark = e.matches;
    };
    mq.addEventListener("change", onSchemeChange);

    void initializeApp();

    return () => {
      mq.removeEventListener("change", onSchemeChange);
    };
  });

  async function initializeApp() {
    try {
      const [info, paths, savedProfiles, savedAppearance, openConns] = await Promise.all([
        api.appInfo(),
        api.getStoragePaths(),
        api.listProfiles(),
        api.loadAppearance(),
        api.listConnections(),
      ]);
      appInfo = info;
      profilesPath = paths.profiles_path;
      appearancePath = paths.appearance_path;
      profiles = savedProfiles;
      appearance = savedAppearance;
      connections = openConns;
      if (openConns.length > 0 && !activeConnectionId) {
        activeConnectionId = openConns[0].connection_id;
      }
    } catch (err) {
      globalError = formatDbError(err);
    }
  }

  async function refreshProfiles() {
    profiles = await api.listProfiles();
  }

  async function handleConnectProfile(profileId: string) {
    globalError = null;
    const opened = await api.connectProfile(profileId);
    connections = await api.listConnections();
    activeConnectionId = opened.connection_id;
    activeScreen = "browser";
  }

  async function handleDisconnect() {
    if (!activeConnection) return;
    const closingId = activeConnection.connection_id;
    try {
      await api.disconnectConnection(closingId);
      connections = await api.listConnections();
      activeConnectionId = connections[0]?.connection_id ?? null;
      queryContextEntity = null;
      queryContextFirstCol = undefined;
      if (!activeConnectionId) {
        activeScreen = "connections";
      }
    } catch (err) {
      globalError = formatDbError(err);
    }
  }

  async function handleOpenInQuery(entity: EntityRef, firstColumn?: string) {
    queryContextEntity = entity;
    queryContextFirstCol = firstColumn;
    if (activeConnection) {
      try {
        const tpls = await api.listTemplatesForDriver(activeConnection.kind, false);
        if (tpls.length > 0) {
          pendingInitialQuery = await api.renderTemplate(
            tpls[0].id,
            templateContextFromEntity(entity, firstColumn, 100),
          );
        }
      } catch (err) {
        globalError = formatDbError(err);
      }
    }
    activeScreen = "query";
  }

  async function handleQuickToggleTheme() {
    const next = cloneAppearance(appearance);
    next.mode = resolvedMode === "dark" ? "light" : "dark";
    appearance = next;
    try {
      appearance = await api.saveAppearance(next);
    } catch {
      // Keep applied in-memory if backend is unavailable in browser preview.
    }
  }

  async function handleSaveAppearance(next: AppearanceSettings) {
    const saved = await api.saveAppearance(next);
    appearance = saved;
  }

  async function handleResetAppearance() {
    const reset = await api.resetAppearance();
    appearance = reset;
  }

  function connectionOptionLabel(conn: ActiveConnection): string {
    const engine = ENGINE_META[conn.kind].label;
    if (conn.kind === "sqlite") {
      return `${conn.name} (${engine})`;
    }
    const target = conn.database || conn.host || "server";
    return `${conn.name} (${engine}, ${target})`;
  }
</script>

{#snippet sidebarNav()}
  <SidebarNav
    appName={appInfo?.name ?? "Database Browser"}
    {activeScreen}
    onSelectScreen={(s) => (activeScreen = s)}
  />
{/snippet}

{#snippet topbar()}
  <header class="topbar">
    <div class="topbar-left">
      {#if activeScreen === "connections"}
        <div class="topbar-title">Connections</div>
      {:else if activeScreen === "settings"}
        <div class="topbar-title">Settings / Appearance</div>
      {:else if connections.length > 0}
        <select
          class="conn-select"
          aria-label="Active connection"
          bind:value={activeConnectionId}
        >
          {#each connections as conn (conn.connection_id)}
            <option value={conn.connection_id}>{connectionOptionLabel(conn)}</option>
          {/each}
        </select>
        {#if activeConnection}
          <span class={["mode-tag", !activeConnection.read_only && "rw"]}>
            {activeConnection.read_only ? "Read-only" : "Read and write"}
          </span>
        {/if}
      {:else}
        <div class="topbar-title">{activeScreen === "browser" ? "Browser" : "Query"}</div>
      {/if}
    </div>

    <div class="topbar-right">
      <button class="btn btn-sm" type="button" onclick={handleQuickToggleTheme}>
        {resolvedMode === "dark" ? "Switch to light" : "Switch to dark"}
      </button>
      {#if (activeScreen === "browser" || activeScreen === "query") && activeConnection}
        <button class="btn btn-sm" type="button" onclick={handleDisconnect}>
          Disconnect
        </button>
      {/if}
    </div>
  </header>

  {#if globalError}
    <div class="global-err-bar">
      <div class="banner error" role="alert">
        <span>{globalError}</span>
        <button class="btn btn-xs" type="button" onclick={() => (globalError = null)}>
          Dismiss
        </button>
      </div>
    </div>
  {/if}
{/snippet}

{#if activeScreen === "connections"}
  <ConnectionsView
    {sidebarNav}
    {topbar}
    {profiles}
    enabledDrivers={appInfo?.enabled_drivers ?? []}
    {profilesPath}
    onProfilesChanged={refreshProfiles}
    onConnected={handleConnectProfile}
  />
{:else if activeScreen === "browser"}
  <BrowserView
    {sidebarNav}
    {topbar}
    connection={activeConnection}
    onOpenInQuery={handleOpenInQuery}
    onGoConnections={() => (activeScreen = "connections")}
  />
{:else if activeScreen === "query"}
  <QueryView
    {sidebarNav}
    {topbar}
    connection={activeConnection}
    contextEntity={queryContextEntity}
    contextFirstColumn={queryContextFirstCol}
    initialQuery={pendingInitialQuery}
    onConsumedInitialQuery={() => (pendingInitialQuery = null)}
    onGoConnections={() => (activeScreen = "connections")}
  />
{:else}
  <AppearanceView
    {sidebarNav}
    {topbar}
    savedAppearance={appearance}
    {systemPrefersDark}
    {appearancePath}
    onSave={handleSaveAppearance}
    onResetAll={handleResetAppearance}
  />
{/if}

<style>
  .global-err-bar {
    padding: 10px 24px 0;
  }
</style>
