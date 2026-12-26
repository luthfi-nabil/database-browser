<script lang="ts">
  import Icons from "./Icons.svelte";

  export type Screen = "connections" | "browser" | "query" | "settings";

  interface Props {
    appName: string;
    activeScreen: Screen;
    onSelectScreen: (screen: Screen) => void;
  }

  let { appName, activeScreen, onSelectScreen }: Props = $props();
</script>

<div class="sidebar-brand">
  <span class="brand-icon" aria-hidden="true">
    <Icons name="database" size={16} />
  </span>
  <span>{appName}</span>
</div>

<nav class="nav" aria-label="Main navigation">
  <button
    type="button"
    class={["nav-link", activeScreen === "connections" && "active"]}
    onclick={() => onSelectScreen("connections")}
  >
    <Icons name="plug" size={16} />
    <span>Connections</span>
  </button>
  <button
    type="button"
    class={["nav-link", activeScreen === "browser" && "active"]}
    onclick={() => onSelectScreen("browser")}
  >
    <Icons name="table" size={16} />
    <span>Browser</span>
  </button>
  <button
    type="button"
    class={["nav-link", activeScreen === "query" && "active"]}
    onclick={() => onSelectScreen("query")}
  >
    <Icons name="terminal" size={16} />
    <span>Query</span>
  </button>
  <button
    type="button"
    class={["nav-link", activeScreen === "settings" && "active"]}
    onclick={() => onSelectScreen("settings")}
  >
    <Icons name="settings" size={16} />
    <span>Settings</span>
  </button>
</nav>
