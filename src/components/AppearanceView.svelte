<script lang="ts">
  import type { Snippet } from "svelte";
  import Icons from "./Icons.svelte";
  import {
    ACCENT_PRESETS,
    DEFAULTS,
    TOKEN_DEFS,
    bestPrimaryText,
    cloneAppearance,
    defaultAppearanceSettings,
    emptyCustomModeTokens,
    evaluateContrast,
    getEffectiveCoreTokens,
    mixHex,
    normalizeHex,
    resolveThemeMode,
    type CoreTokens,
  } from "../lib/theme";
  import { formatDbError, type AppearanceSettings, type ThemeMode } from "../lib/types";

  interface Props {
    sidebarNav: Snippet;
    topbar: Snippet;
    savedAppearance: AppearanceSettings;
    systemPrefersDark: boolean;
    appearancePath: string;
    onSave: (next: AppearanceSettings) => Promise<void>;
    onResetAll: () => Promise<void>;
  }

  let {
    sidebarNav,
    topbar,
    savedAppearance,
    systemPrefersDark,
    appearancePath,
    onSave,
    onResetAll,
  }: Props = $props();

  let draft = $state<AppearanceSettings>(defaultAppearanceSettings());
  let customAccentInput = $state("#58a6ff");
  let tokenHexDrafts = $state<Record<keyof CoreTokens, string>>({
    background: "#0d1117",
    surface: "#161b22",
    primary: "#58a6ff",
    text: "#e6edf3",
    border: "#30363d",
  });
  let dirty = $state(false);
  let saveMessage = $state("Saved in appearance.json");
  let saveError = $state<string | null>(null);
  let saving = $state(false);

  $effect(() => {
    if (!dirty) {
      draft = cloneAppearance(savedAppearance);
    }
  });

  let resolved = $derived(resolveThemeMode(draft.mode, systemPrefersDark));
  let basePalette = $derived(DEFAULTS[resolved]);
  let effectiveTokens = $derived(getEffectiveCoreTokens(draft, resolved));
  let contrastChecks = $derived(evaluateContrast(effectiveTokens));
  let failingChecks = $derived(contrastChecks.filter((c) => !c.pass));

  let previewStyle = $derived.by(() => {
    const t = effectiveTokens;
    const primaryText = bestPrimaryText(t.primary);
    const mutedText = mixHex(t.text, t.background, 0.65);
    const borderSubtle = mixHex(t.border, t.surface, 0.55);
    return [
      `--pv-bg: ${t.background}`,
      `--pv-surface: ${t.surface}`,
      `--pv-primary: ${t.primary}`,
      `--pv-primary-text: ${primaryText}`,
      `--pv-text: ${t.text}`,
      `--pv-text-muted: ${mutedText}`,
      `--pv-border: ${t.border}`,
      `--pv-border-subtle: ${borderSubtle}`,
    ].join("; ");
  });

  let hasCustomInMode = $derived(
    Object.values(draft.customTokens[resolved]).some((v) => v !== null) ||
      draft.accentPreset !== "blue",
  );

  $effect(() => {
    customAccentInput = effectiveTokens.primary.toLowerCase();
    tokenHexDrafts = {
      background: effectiveTokens.background.toLowerCase(),
      surface: effectiveTokens.surface.toLowerCase(),
      primary: effectiveTokens.primary.toLowerCase(),
      text: effectiveTokens.text.toLowerCase(),
      border: effectiveTokens.border.toLowerCase(),
    };
  });

  function markDirty() {
    dirty = true;
    saveError = null;
    saveMessage = "Unsaved preview changes";
  }

  function setMode(mode: ThemeMode) {
    draft.mode = mode;
    markDirty();
  }

  function selectAccentPreset(presetId: string) {
    const preset = ACCENT_PRESETS.find((p) => p.id === presetId);
    if (!preset) return;
    draft.accentPreset = preset.id;
    draft.customAccent = null;
    draft.customTokens[resolved].primary = null;
    markDirty();
  }

  function applyCustomAccent() {
    const normalized = normalizeHex(customAccentInput);
    if (!normalized) return;
    draft.accentPreset = "custom";
    draft.customAccent = normalized;
    draft.customTokens[resolved].primary =
      normalized === basePalette.primary.toLowerCase() ? null : normalized;
    markDirty();
  }

  function setTokenColor(key: keyof CoreTokens, rawHex: string) {
    const normalized = normalizeHex(rawHex);
    if (!normalized) {
      tokenHexDrafts[key] = effectiveTokens[key].toLowerCase();
      return;
    }
    const isDefault = normalized === basePalette[key].toLowerCase();
    draft.customTokens[resolved][key] = isDefault ? null : normalized;
    if (key === "primary") {
      const matched = ACCENT_PRESETS.find((p) => p[resolved].toLowerCase() === normalized);
      draft.accentPreset = matched ? matched.id : "custom";
      draft.customAccent = matched ? null : normalized;
    }
    markDirty();
  }

  function resetToken(key: keyof CoreTokens) {
    draft.customTokens[resolved][key] = null;
    if (key === "primary") {
      draft.accentPreset = "blue";
      draft.customAccent = null;
    }
    markDirty();
  }

  async function handleResetMode() {
    draft.customTokens[resolved] = emptyCustomModeTokens();
    draft.accentPreset = "blue";
    draft.customAccent = null;
    markDirty();
    saveMessage = `Reset to ${basePalette.name} defaults (click Save changes to persist)`;
  }

  async function handleSave() {
    saving = true;
    saveError = null;
    try {
      await onSave(cloneAppearance(draft));
      dirty = false;
      saveMessage = "Saved to appearance.json";
    } catch (err) {
      saveError = formatDbError(err);
    } finally {
      saving = false;
    }
  }

  async function handleFullReset() {
    saving = true;
    saveError = null;
    try {
      await onResetAll();
      dirty = false;
      saveMessage = "Reset to defaults in appearance.json";
    } catch (err) {
      saveError = formatDbError(err);
    } finally {
      saving = false;
    }
  }

  function isTokenModified(key: keyof CoreTokens): boolean {
    const override = draft.customTokens[resolved][key];
    if (override !== null && override.toLowerCase() !== basePalette[key].toLowerCase()) {
      return true;
    }
    if (key === "primary" && effectiveTokens.primary.toLowerCase() !== basePalette.primary.toLowerCase()) {
      return true;
    }
    return false;
  }
</script>

<div class="app">
  <aside class="sidebar">
    {@render sidebarNav()}
    <div class="sidebar-section">
      <div class="sidebar-section-head">
        <h2>Settings</h2>
      </div>
      <div class="settings-nav">
        <button class="settings-item selected" type="button">
          <span class="settings-item-title">Appearance</span>
          <span class="settings-item-sub">Theme mode, accent, custom tokens</span>
        </button>
      </div>
    </div>
    <div class="sidebar-footer">
      <div>Dark default: Void Space</div>
      <div>Light default: Cloud Canvas</div>
      <div><code>appearance.json</code></div>
    </div>
  </aside>

  <div class="main">
    {@render topbar()}
    <main class="workspace-pane">
    <div class="settings-shell">
      <div class="page-head">
        <div>
          <h1>Appearance</h1>
          <p>Configure light, dark, or system theme, choose an accent colour, or edit core CSS colour tokens.</p>
        </div>
        <div class="page-head-actions">
          <button class="btn btn-sm" type="button" onclick={handleFullReset} disabled={saving}>
            Reset to default
          </button>
          <button class="btn btn-sm btn-primary" type="button" onclick={handleSave} disabled={saving}>
            Save changes
          </button>
        </div>
      </div>

      {#if saveError}
        <div class="banner error" role="alert">{saveError}</div>
      {/if}

      <div class="two-col">
        <div class="controls-col">
          <section class="section-block" aria-labelledby="modeHeading">
            <div class="section-head">
              <h2 id="modeHeading">Theme mode</h2>
              <span class="section-sub">
                {#if draft.mode === "system"}
                  System follows Windows ({basePalette.name}, {resolved})
                {:else}
                  Active palette: {basePalette.name} ({resolved})
                {/if}
              </span>
            </div>
            <div class="mode-group" role="radiogroup" aria-label="Theme mode">
              <button
                class={["mode-btn", draft.mode === "light" && "active"]}
                type="button"
                role="radio"
                aria-checked={draft.mode === "light"}
                onclick={() => setMode("light")}
              >
                <Icons name="sun" size={16} />
                <span>Light</span>
              </button>
              <button
                class={["mode-btn", draft.mode === "dark" && "active"]}
                type="button"
                role="radio"
                aria-checked={draft.mode === "dark"}
                onclick={() => setMode("dark")}
              >
                <Icons name="moon" size={16} />
                <span>Dark</span>
              </button>
              <button
                class={["mode-btn", draft.mode === "system" && "active"]}
                type="button"
                role="radio"
                aria-checked={draft.mode === "system"}
                onclick={() => setMode("system")}
              >
                <Icons name="monitor" size={16} />
                <span>System</span>
              </button>
            </div>
          </section>

          <section class="section-block" aria-labelledby="accentHeading">
            <div class="section-head">
              <h2 id="accentHeading">Accent colour</h2>
              <span class="section-sub">Updates --primary and focus ring</span>
            </div>
            <div class="accent-grid">
              {#each ACCENT_PRESETS as preset (preset.id)}
                <button
                  class={["accent-btn", effectiveTokens.primary.toLowerCase() === preset[resolved].toLowerCase() && "active"]}
                  type="button"
                  onclick={() => selectAccentPreset(preset.id)}
                >
                  <span class="swatch-box" style={`background:${preset[resolved]};`}></span>
                  <span>{preset.label}</span>
                  <span class="accent-hex">{preset[resolved]}</span>
                </button>
              {/each}
            </div>

            <div class="custom-accent-row">
              <div class="field">
                <label for="customAccentHex">Custom accent</label>
                <div class="accent-input-pair">
                  <input
                    class="color-picker"
                    type="color"
                    aria-label="Custom accent colour picker"
                    value={customAccentInput}
                    oninput={(e) => {
                      customAccentInput = (e.currentTarget as HTMLInputElement).value.toLowerCase();
                    }}
                  />
                  <input
                    class="input input-mono hex-input"
                    type="text"
                    id="customAccentHex"
                    bind:value={customAccentInput}
                    maxlength={7}
                  />
                </div>
              </div>
              <button class="btn btn-sm" type="button" onclick={applyCustomAccent}>
                Use custom accent
              </button>
            </div>
          </section>

          <section class="section-block" aria-labelledby="tokensHeading">
            <div class="section-head">
              <h2 id="tokensHeading">Custom colours</h2>
              <span class="section-sub">Overrides apply to the active mode</span>
            </div>
            <div class="token-list">
              {#each TOKEN_DEFS as def (def.key)}
                <div class="token-row">
                  <div class="token-meta">
                    <div class="token-label-line">
                      <label class="token-label" for={`hex-${def.key}`}>{def.label}</label>
                      <span class="token-name">{def.cssVar}</span>
                      {#if isTokenModified(def.key)}
                        <span class="token-modified">Modified</span>
                      {/if}
                    </div>
                    <div class="token-default">Default: {basePalette[def.key]}</div>
                  </div>
                  <div class="token-controls">
                    <input
                      class="color-picker"
                      type="color"
                      aria-label={`${def.label} colour picker`}
                      value={effectiveTokens[def.key]}
                      oninput={(e) => setTokenColor(def.key, (e.currentTarget as HTMLInputElement).value)}
                    />
                    <input
                      class="input input-mono hex-input"
                      type="text"
                      id={`hex-${def.key}`}
                      bind:value={tokenHexDrafts[def.key]}
                      maxlength={7}
                      onchange={() => setTokenColor(def.key, tokenHexDrafts[def.key])}
                    />
                    <button
                      class="btn btn-xs"
                      type="button"
                      disabled={!isTokenModified(def.key)}
                      onclick={() => resetToken(def.key)}
                    >
                      Reset
                    </button>
                  </div>
                </div>
              {/each}
            </div>
          </section>
        </div>

        <div class="preview-col">
          <section class="section-block" aria-labelledby="previewHeading">
            <div class="section-head">
              <h2 id="previewHeading">Live preview</h2>
              <span class="section-sub">
                {resolved === "dark" ? "Dark" : "Light"} {hasCustomInMode ? "custom preview" : `default (${basePalette.name})`}
              </span>
            </div>

            <div class="preview-frame" style={previewStyle}>
              <div class="pv-topbar">
                <span class="pv-crumb">shop_demo / public / orders</span>
                <div class="pv-actions">
                  <span class="pv-btn">Reload</span>
                  <span class="pv-btn pv-btn-primary">Run query</span>
                </div>
              </div>
              <div class="pv-tabs">
                <span class="pv-tab active">Data</span>
                <span class="pv-tab">Structure</span>
              </div>
              <div class="pv-body">
                <div class="pv-field">
                  <span class="pv-label">Filter rows</span>
                  <div class="pv-input">status = 'paid' ORDER BY id DESC</div>
                </div>
                <div class="pv-table-wrap">
                  <table class="pv-table">
                    <thead>
                      <tr>
                        <th>id</th>
                        <th>customer</th>
                        <th>total</th>
                        <th>status</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr>
                        <td class="mono">1042</td>
                        <td>A. Rahman</td>
                        <td class="mono">149.00</td>
                        <td class="muted">paid</td>
                      </tr>
                      <tr>
                        <td class="mono">1041</td>
                        <td>M. Chen</td>
                        <td class="mono">84.50</td>
                        <td class="muted">paid</td>
                      </tr>
                      <tr>
                        <td class="mono">1040</td>
                        <td>D. Silva</td>
                        <td class="mono">210.00</td>
                        <td class="muted">pending</td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              </div>
            </div>
          </section>

          <div class={["contrast-banner", failingChecks.length === 0 && "pass"]} role="alert">
            <Icons name={failingChecks.length > 0 ? "alert-triangle" : "check-circle"} size={18} />
            <div class="contrast-banner-body">
              <div class="contrast-banner-title">
                {failingChecks.length > 0 ? "Low contrast warning" : "Contrast checks pass"}
              </div>
              <div>
                {#if failingChecks.length > 0}
                  {failingChecks.map((f) => `${f.label} is ${f.ratio.toFixed(1)}:1`).join(", ")}.
                  Increase contrast to at least 4.5:1 for readable text or reset to defaults.
                {:else}
                  Text on background is {contrastChecks[0].ratio.toFixed(1)}:1 and text on surface is {contrastChecks[1].ratio.toFixed(1)}:1.
                {/if}
              </div>
            </div>
            {#if failingChecks.length > 0}
              <button class="btn btn-xs" type="button" onclick={handleResetMode}>Reset</button>
            {/if}
          </div>

          <section class="section-block" aria-labelledby="contrastHeading">
            <div class="section-head">
              <h2 id="contrastHeading">Contrast check</h2>
              <span class="section-sub">WCAG AA target: 4.5:1 text, 3.0:1 accent</span>
            </div>
            <div class="contrast-table-wrap">
              <table class="contrast-table">
                <thead>
                  <tr>
                    <th>Pair</th>
                    <th>Ratio</th>
                    <th>Status</th>
                  </tr>
                </thead>
                <tbody>
                  {#each contrastChecks as c (c.label)}
                    <tr>
                      <td>{c.label}</td>
                      <td class="contrast-ratio">{c.ratio.toFixed(1)}:1</td>
                      <td>
                        <span class={["status-tag", !c.pass && "warn"]}>
                          {c.pass ? "Pass" : `Low (min ${c.min.toFixed(1)}:1)`}
                        </span>
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          </section>

          <div class="save-note">
            <code title={appearancePath}>{appearancePath}</code>
            <span>{saveMessage}</span>
          </div>
        </div>
      </div>
    </div>
  </main>
  </div>
</div>

<style>
  .settings-nav {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 0 4px;
  }

  .settings-item {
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

  .settings-item:hover {
    background: var(--surface-hover);
  }

  .settings-item.selected {
    background: var(--surface-active);
    border-color: var(--primary);
  }

  .settings-item-title {
    font-weight: 600;
    font-size: 13.5px;
    color: var(--text);
  }

  .settings-item-sub {
    font-size: 12px;
    color: var(--text-muted);
  }

  .sidebar-footer {
    padding: 12px 16px;
    border-top: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 12px;
    color: var(--text-muted);
  }

  .sidebar-footer code {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text);
  }

  .workspace-pane {
    flex: 1;
    min-width: 0;
    overflow-y: auto;
    padding: 20px 32px;
  }

  .settings-shell {
    max-width: 1120px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .page-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 16px;
    padding-bottom: 12px;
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
    margin-top: 3px;
  }

  .page-head-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .two-col {
    display: grid;
    grid-template-columns: minmax(0, 1.06fr) minmax(0, 0.94fr);
    gap: 28px;
    align-items: start;
  }

  @media (max-width: 1100px) {
    .two-col {
      grid-template-columns: 1fr;
    }
  }

  .controls-col {
    display: flex;
    flex-direction: column;
    gap: 18px;
  }

  .preview-col {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .section-block {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .section-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
  }

  .section-head h2 {
    font-size: 15px;
    font-weight: 600;
    color: var(--text);
  }

  .section-sub {
    font-size: 12.5px;
    color: var(--text-muted);
  }

  .mode-group {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 8px;
  }

  .mode-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 9px 12px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text-muted);
    font-size: 13.5px;
    font-weight: 500;
    transition: background-color 150ms ease, border-color 150ms ease, color 150ms ease;
  }

  .mode-btn:hover {
    background: var(--surface-hover);
    color: var(--text);
  }

  .mode-btn.active {
    border-color: var(--primary);
    background: var(--surface-active);
    color: var(--text);
    font-weight: 600;
  }

  .accent-grid {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 8px;
  }

  .accent-btn {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text);
    font-size: 13px;
    font-weight: 500;
    transition: background-color 150ms ease, border-color 150ms ease;
  }

  .accent-btn:hover {
    background: var(--surface-hover);
  }

  .accent-btn.active {
    border-color: var(--primary);
    background: var(--surface-active);
    font-weight: 600;
  }

  .swatch-box {
    width: 14px;
    height: 14px;
    border-radius: 3px;
    border: 1px solid var(--border);
    flex-shrink: 0;
  }

  .accent-hex {
    margin-left: auto;
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .custom-accent-row {
    display: flex;
    align-items: flex-end;
    gap: 10px;
    padding-top: 4px;
  }

  .accent-input-pair {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: 5px;
  }

  .field label {
    font-size: 13px;
    font-weight: 500;
    color: var(--text);
  }

  .hex-input {
    width: 104px;
    padding: 6px 10px;
  }

  .color-picker {
    width: 34px;
    height: 32px;
    padding: 2px;
    border: 1px solid var(--border);
    border-radius: 6px;
    background: var(--surface);
    cursor: pointer;
    flex-shrink: 0;
  }

  .token-list {
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface);
    overflow: hidden;
  }

  .token-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 14px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .token-row:last-child {
    border-bottom: none;
  }

  .token-meta {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .token-label-line {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .token-label {
    font-size: 13.5px;
    font-weight: 500;
    color: var(--text);
  }

  .token-name {
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--text-muted);
  }

  .token-default {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .token-modified {
    font-size: 11px;
    font-weight: 500;
    color: var(--warn-text);
    border: 1px solid var(--warn-border);
    background: var(--warn-bg);
    border-radius: 4px;
    padding: 0 5px;
  }

  .token-controls {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .preview-frame {
    border: 1px solid var(--border);
    border-radius: 8px;
    overflow: hidden;
    background: var(--pv-bg, var(--background));
    color: var(--pv-text, var(--text));
  }

  .pv-topbar {
    padding: 10px 14px;
    background: var(--pv-surface, var(--surface));
    border-bottom: 1px solid var(--pv-border, var(--border));
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .pv-crumb {
    font-family: var(--font-mono);
    font-size: 12.5px;
    font-weight: 600;
    color: var(--pv-text, var(--text));
  }

  .pv-actions {
    display: flex;
    gap: 6px;
  }

  .pv-btn {
    padding: 5px 10px;
    border-radius: 6px;
    font-size: 12.5px;
    font-weight: 500;
    border: 1px solid var(--pv-border, var(--border));
    background: var(--pv-surface, var(--surface));
    color: var(--pv-text, var(--text));
  }

  .pv-btn-primary {
    background: var(--pv-primary, var(--primary));
    border-color: var(--pv-primary, var(--primary));
    color: var(--pv-primary-text, var(--primary-text));
    font-weight: 600;
  }

  .pv-tabs {
    display: flex;
    gap: 16px;
    padding: 0 14px;
    background: var(--pv-surface, var(--surface));
    border-bottom: 1px solid var(--pv-border, var(--border));
  }

  .pv-tab {
    padding: 8px 2px;
    font-size: 13px;
    font-weight: 500;
    color: var(--pv-text-muted, var(--text-muted));
    border-bottom: 2px solid transparent;
  }

  .pv-tab.active {
    color: var(--pv-text, var(--text));
    border-bottom-color: var(--pv-primary, var(--primary));
    font-weight: 600;
  }

  .pv-body {
    padding: 12px 14px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .pv-field {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .pv-label {
    font-size: 12px;
    font-weight: 500;
    color: var(--pv-text, var(--text));
  }

  .pv-input {
    padding: 5px 9px;
    border-radius: 6px;
    font-size: 12.5px;
    border: 1px solid var(--pv-border, var(--border));
    background: var(--pv-bg, var(--background));
    color: var(--pv-text, var(--text));
    font-family: var(--font-mono);
  }

  .pv-table-wrap {
    border: 1px solid var(--pv-border, var(--border));
    border-radius: 6px;
    overflow: hidden;
    background: var(--pv-surface, var(--surface));
  }

  .pv-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12.5px;
  }

  .pv-table th,
  .pv-table td {
    padding: 6px 10px;
    text-align: left;
    border-bottom: 1px solid var(--pv-border-subtle, var(--border-subtle));
  }

  .pv-table tr:last-child td {
    border-bottom: none;
  }

  .pv-table th {
    font-weight: 600;
    color: var(--pv-text-muted, var(--text-muted));
    font-size: 12px;
  }

  .pv-table td.mono {
    font-family: var(--font-mono);
  }

  .pv-table td.muted {
    color: var(--pv-text-muted, var(--text-muted));
  }

  .contrast-banner {
    padding: 10px 12px;
    border-radius: 6px;
    border: 1px solid var(--warn-border);
    background: var(--warn-bg);
    color: var(--warn-text);
    display: flex;
    align-items: flex-start;
    gap: 10px;
    font-size: 12.5px;
    line-height: 1.45;
  }

  .contrast-banner.pass {
    border-color: var(--success-border);
    background: var(--success-bg);
    color: var(--success-text);
  }

  .contrast-banner-body {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .contrast-banner-title {
    font-weight: 600;
  }

  .contrast-table-wrap {
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface);
    overflow: hidden;
  }

  .contrast-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12.5px;
  }

  .contrast-table th,
  .contrast-table td {
    padding: 6px 12px;
    text-align: left;
    border-bottom: 1px solid var(--border-subtle);
  }

  .contrast-table tr:last-child td {
    border-bottom: none;
  }

  .contrast-table th {
    font-size: 12px;
    font-weight: 600;
    color: var(--text-muted);
  }

  .contrast-ratio {
    font-family: var(--font-mono);
    font-size: 12.5px;
  }

  .status-tag {
    display: inline-block;
    padding: 1px 6px;
    border-radius: 4px;
    font-size: 11.5px;
    font-weight: 500;
    border: 1px solid var(--success-border);
    background: var(--success-bg);
    color: var(--success-text);
  }

  .status-tag.warn {
    border-color: var(--warn-border);
    background: var(--warn-bg);
    color: var(--warn-text);
  }

  .save-note {
    font-size: 12px;
    color: var(--text-muted);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .save-note code {
    font-family: var(--font-mono);
    font-size: 11.5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .save-note span {
    white-space: nowrap;
  }
</style>
