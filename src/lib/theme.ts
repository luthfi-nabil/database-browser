import type {
  AppearanceSettings,
  CustomModeTokens,
  ResolvedThemeMode,
  ThemeMode,
} from "./types";

export interface CoreTokens {
  background: string;
  surface: string;
  primary: string;
  text: string;
  border: string;
}

export interface PaletteDefaults extends CoreTokens {
  name: string;
  surfaceHover: string;
  surfaceActive: string;
  primaryText: string;
  primaryHover: string;
  borderSubtle: string;
  textMuted: string;
}

export interface AccentPreset {
  id: string;
  label: string;
  dark: string;
  light: string;
}

export interface TokenDef {
  key: keyof CoreTokens;
  label: string;
  cssVar: string;
}

export interface ContrastCheckItem {
  label: string;
  ratio: number;
  min: number;
  pass: boolean;
}

export const DEFAULTS: Record<ResolvedThemeMode, PaletteDefaults> = {
  dark: {
    name: "Void Space",
    background: "#0d1117",
    surface: "#161b22",
    surfaceHover: "#1f2630",
    surfaceActive: "#212834",
    primary: "#58a6ff",
    primaryText: "#0d1117",
    primaryHover: "#79b8ff",
    border: "#30363d",
    borderSubtle: "#21262d",
    text: "#e6edf3",
    textMuted: "#8b949e",
  },
  light: {
    name: "Cloud Canvas",
    background: "#fafafa",
    surface: "#ffffff",
    surfaceHover: "#f4f4f5",
    surfaceActive: "#eef2ff",
    primary: "#2563eb",
    primaryText: "#ffffff",
    primaryHover: "#1d4ed8",
    border: "#d4d4d8",
    borderSubtle: "#e4e4e7",
    text: "#18181b",
    textMuted: "#52525b",
  },
};

export const ACCENT_PRESETS: AccentPreset[] = [
  { id: "blue", label: "Blue", dark: "#58a6ff", light: "#2563eb" },
  { id: "sky", label: "Sky", dark: "#38bdf8", light: "#0369a1" },
  { id: "teal", label: "Teal", dark: "#2dd4bf", light: "#0f766e" },
  { id: "green", label: "Green", dark: "#3fb950", light: "#15803d" },
  { id: "indigo", label: "Indigo", dark: "#818cf8", light: "#4f46e5" },
  { id: "amber", label: "Amber", dark: "#e3b341", light: "#b45309" },
];

export const TOKEN_DEFS: TokenDef[] = [
  { key: "background", label: "Background", cssVar: "--background" },
  { key: "surface", label: "Surface", cssVar: "--surface" },
  { key: "primary", label: "Primary accent", cssVar: "--primary" },
  { key: "text", label: "Text", cssVar: "--text" },
  { key: "border", label: "Border", cssVar: "--border" },
];

export function emptyCustomModeTokens(): CustomModeTokens {
  return {
    background: null,
    surface: null,
    primary: null,
    text: null,
    border: null,
  };
}

export function defaultAppearanceSettings(): AppearanceSettings {
  return {
    version: 1,
    mode: "dark",
    accentPreset: "blue",
    customAccent: null,
    customTokens: {
      dark: emptyCustomModeTokens(),
      light: emptyCustomModeTokens(),
    },
  };
}

export function cloneAppearance(settings: AppearanceSettings): AppearanceSettings {
  return {
    version: settings.version,
    mode: settings.mode,
    accentPreset: settings.accentPreset,
    customAccent: settings.customAccent,
    customTokens: {
      dark: { ...settings.customTokens.dark },
      light: { ...settings.customTokens.light },
    },
  };
}

export function resolveThemeMode(
  mode: ThemeMode,
  systemPrefersDark: boolean,
): ResolvedThemeMode {
  if (mode === "system") {
    return systemPrefersDark ? "dark" : "light";
  }
  return mode;
}

export function isValidHex(str: string): boolean {
  return /^#[0-9a-fA-F]{6}$/.test(str);
}

export function normalizeHex(raw: string): string | null {
  let clean = raw.trim().toLowerCase();
  if (!clean.startsWith("#")) {
    clean = `#${clean}`;
  }
  return isValidHex(clean) ? clean : null;
}

export function hexToRgb(hex: string): [number, number, number] {
  const clean = hex.replace("#", "");
  return [
    parseInt(clean.slice(0, 2), 16),
    parseInt(clean.slice(2, 4), 16),
    parseInt(clean.slice(4, 6), 16),
  ];
}

export function rgbToHex(r: number, g: number, b: number): string {
  const toHex = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n)))
      .toString(16)
      .padStart(2, "0");
  return `#${toHex(r)}${toHex(g)}${toHex(b)}`;
}

export function mixHex(hexA: string, hexB: string, weightA: number): string {
  const [r1, g1, b1] = hexToRgb(hexA);
  const [r2, g2, b2] = hexToRgb(hexB);
  const w = weightA;
  return rgbToHex(
    r1 * w + r2 * (1 - w),
    g1 * w + g2 * (1 - w),
    b1 * w + b2 * (1 - w),
  );
}

export function relativeLuminance(hex: string): number {
  const [r, g, b] = hexToRgb(hex).map((v) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrastRatio(hexA: string, hexB: string): number {
  const l1 = relativeLuminance(hexA);
  const l2 = relativeLuminance(hexB);
  const bright = Math.max(l1, l2);
  const dark = Math.min(l1, l2);
  return (bright + 0.05) / (dark + 0.05);
}

export function bestPrimaryText(primaryHex: string): string {
  const darkContrast = contrastRatio("#0d1117", primaryHex);
  const lightContrast = contrastRatio("#ffffff", primaryHex);
  return darkContrast >= lightContrast ? "#0d1117" : "#ffffff";
}

export function getEffectiveCoreTokens(
  settings: AppearanceSettings,
  resolved: ResolvedThemeMode,
): CoreTokens {
  const base = DEFAULTS[resolved];
  const overrides = settings.customTokens[resolved];
  const preset = ACCENT_PRESETS.find((p) => p.id === settings.accentPreset);
  const presetPrimary = preset ? preset[resolved] : base.primary;

  const primary =
    (overrides.primary && isValidHex(overrides.primary) ? overrides.primary : null) ??
    (settings.accentPreset === "custom" &&
    settings.customAccent &&
    isValidHex(settings.customAccent)
      ? settings.customAccent
      : null) ??
    presetPrimary;

  return {
    background:
      overrides.background && isValidHex(overrides.background)
        ? overrides.background
        : base.background,
    surface:
      overrides.surface && isValidHex(overrides.surface)
        ? overrides.surface
        : base.surface,
    primary,
    text: overrides.text && isValidHex(overrides.text) ? overrides.text : base.text,
    border:
      overrides.border && isValidHex(overrides.border)
        ? overrides.border
        : base.border,
  };
}

export function evaluateContrast(tokens: CoreTokens): ContrastCheckItem[] {
  const primaryText = bestPrimaryText(tokens.primary);
  const raw = [
    {
      label: "Text on background",
      ratio: contrastRatio(tokens.text, tokens.background),
      min: 4.5,
    },
    {
      label: "Text on surface",
      ratio: contrastRatio(tokens.text, tokens.surface),
      min: 4.5,
    },
    {
      label: "Primary button text",
      ratio: contrastRatio(primaryText, tokens.primary),
      min: 4.5,
    },
    {
      label: "Accent on surface",
      ratio: contrastRatio(tokens.primary, tokens.surface),
      min: 3.0,
    },
  ];
  return raw.map((item) => ({ ...item, pass: item.ratio >= item.min }));
}

export function computeDerivedCssVars(
  resolved: ResolvedThemeMode,
  tokens: CoreTokens,
): Record<string, string> {
  const base = DEFAULTS[resolved];
  const isDefaultBg = tokens.background.toLowerCase() === base.background;
  const isDefaultSurface = tokens.surface.toLowerCase() === base.surface;
  const isDefaultPrimary = tokens.primary.toLowerCase() === base.primary;
  const isDefaultText = tokens.text.toLowerCase() === base.text;
  const isDefaultBorder = tokens.border.toLowerCase() === base.border;

  const primaryText = isDefaultPrimary
    ? base.primaryText
    : bestPrimaryText(tokens.primary);
  const primaryHover = isDefaultPrimary
    ? base.primaryHover
    : mixHex(tokens.primary, resolved === "dark" ? "#ffffff" : "#000000", 0.9);
  const surfaceHover =
    isDefaultSurface && isDefaultText
      ? base.surfaceHover
      : mixHex(tokens.surface, tokens.text, 0.92);
  const surfaceActive =
    isDefaultSurface && isDefaultPrimary
      ? base.surfaceActive
      : mixHex(tokens.surface, tokens.primary, 0.88);
  const borderSubtle =
    isDefaultBorder && isDefaultSurface
      ? base.borderSubtle
      : mixHex(tokens.border, tokens.surface, 0.55);
  const textMuted =
    isDefaultText && isDefaultBg
      ? base.textMuted
      : mixHex(tokens.text, tokens.background, 0.65);

  return {
    "--background": tokens.background,
    "--surface": tokens.surface,
    "--surface-hover": surfaceHover,
    "--surface-active": surfaceActive,
    "--primary": tokens.primary,
    "--primary-text": primaryText,
    "--primary-hover": primaryHover,
    "--border": tokens.border,
    "--border-subtle": borderSubtle,
    "--text": tokens.text,
    "--text-muted": textMuted,
    "--ring": tokens.primary,
  };
}

export function applyAppearanceToDocument(
  settings: AppearanceSettings,
  systemPrefersDark: boolean,
): ResolvedThemeMode {
  const resolved = resolveThemeMode(settings.mode, systemPrefersDark);
  const root = document.documentElement;
  root.setAttribute("data-theme", resolved);

  const tokens = getEffectiveCoreTokens(settings, resolved);
  const vars = computeDerivedCssVars(resolved, tokens);
  for (const [key, value] of Object.entries(vars)) {
    root.style.setProperty(key, value);
  }
  return resolved;
}
