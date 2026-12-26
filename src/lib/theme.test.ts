import test from "node:test";
import assert from "node:assert/strict";
import {
  ACCENT_PRESETS,
  DEFAULTS,
  bestPrimaryText,
  computeDerivedCssVars,
  defaultAppearanceSettings,
  evaluateContrast,
  getEffectiveCoreTokens,
  normalizeHex,
  resolveThemeMode,
} from "./theme.ts";
import {
  TEMPLATE_LANGUAGE_LABELS,
  templateContextFromEntity,
} from "./templates.ts";
import type { ResolvedThemeMode, TemplateLanguage } from "./types.ts";

test("all 6 curated accent presets pass WCAG AA in both dark and light modes", () => {
  const modes: ResolvedThemeMode[] = ["dark", "light"];
  for (const mode of modes) {
    for (const preset of ACCENT_PRESETS) {
      const settings = defaultAppearanceSettings();
      settings.mode = mode;
      settings.accentPreset = preset.id;
      const tokens = getEffectiveCoreTokens(settings, mode);
      const checks = evaluateContrast(tokens);
      for (const c of checks) {
        assert.equal(
          c.pass,
          true,
          `${mode}/${preset.id} failed ${c.label}: ${c.ratio.toFixed(2)}:1`,
        );
      }
      const vars = computeDerivedCssVars(mode, tokens);
      assert.equal(vars["--primary"], preset[mode]);
      assert.equal(vars["--ring"], preset[mode]);
      assert.equal(vars["--primary-text"], bestPrimaryText(preset[mode]));
    }
  }
});

test("low-contrast custom text triggers WCAG warning and per-mode overrides stay isolated", () => {
  const settings = defaultAppearanceSettings();
  settings.mode = "system";
  settings.customTokens.dark.text = "#6e7681";

  const darkTokens = getEffectiveCoreTokens(settings, "dark");
  const darkChecks = evaluateContrast(darkTokens);
  assert.equal(darkChecks[0].pass, false);
  assert.equal(darkChecks[1].pass, false);

  // Switching System mode to light uses Cloud Canvas defaults, not dark custom overrides.
  assert.equal(resolveThemeMode("system", false), "light");
  const lightTokens = getEffectiveCoreTokens(settings, "light");
  assert.equal(lightTokens.text, DEFAULTS.light.text);
  assert.equal(
    evaluateContrast(lightTokens).every((c) => c.pass),
    true,
  );
});

test("normalizeHex accepts #RRGGBB with or without leading hash and rejects invalid input", () => {
  assert.equal(normalizeHex("58A6FF"), "#58a6ff");
  assert.equal(normalizeHex(" #2563EB "), "#2563eb");
  assert.equal(normalizeHex("#xyz"), null);
  assert.equal(normalizeHex("#12345"), null);
});

test("template context helper maps Browser selection cleanly for all 6 languages", () => {
  const languages: TemplateLanguage[] = [
    "sql",
    "sqlite",
    "postgres",
    "mysql",
    "mssql",
    "mongo",
  ];
  for (const lang of languages) {
    assert.ok(TEMPLATE_LANGUAGE_LABELS[lang].length > 0);
  }

  const ctx = templateContextFromEntity(
    { database: "shop_demo", schema: "public", name: "orders", kind: "table" },
    "coupon_code",
    250,
  );
  assert.deepEqual(ctx, {
    database: "shop_demo",
    schema: "public",
    table: "orders",
    column: "coupon_code",
    limit: 250,
  });

  const emptyCtx = templateContextFromEntity(null);
  assert.deepEqual(emptyCtx, {
    database: null,
    schema: null,
    table: null,
    column: null,
    limit: 100,
  });
});
