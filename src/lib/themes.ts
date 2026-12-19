import type { ITheme } from "@xterm/xterm";
import type { ThemeConfig } from "./ipc";

export interface ThemePalette {
  id: string;
  name: string;
  subtitle: string;
  isLight?: boolean;
  bgHex: string;
  surfaceHex: string;
  elevatedHex: string;
  fgHex: string;
  cursorHex: string;
  accentHex: string;
  borderHex: string;
  /** 16 ANSI colors: [black, red, green, yellow, blue, magenta, cyan, white, brightBlack..brightWhite] */
  ansi16: readonly [
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
  ];
}

export const DEFAULT_THEME_CONFIG: ThemeConfig = {
  preset: "termon",
  font_size: 14,
  ui_transparency_pct: 0,
  window_opacity_pct: 100,
  sync_text_to_border: false,
  ui_border_hex: null,
  ui_text_hex: null,
  term_bg_hex: null,
  term_fg_hex: null,
  term_cursor_hex: null,
};

/**
 * Curated 16-color terminal + UI palettes:
 * Termon Obsidian Indigo (default) + all 7 BroCode Terminal palettes + Clean Light.
 */
export const TERMON_THEMES: readonly ThemePalette[] = [
  {
    id: "termon",
    name: "Termon Obsidian",
    subtitle: "Default indigo glass",
    bgHex: "#0f1117",
    surfaceHex: "#151821",
    elevatedHex: "#1c202c",
    fgHex: "#e2e8f0",
    cursorHex: "#818cf8",
    accentHex: "#6366f1",
    borderHex: "#343d54",
    ansi16: [
      "#181c26",
      "#f87171",
      "#4ade80",
      "#facc15",
      "#60a5fa",
      "#c084fc",
      "#22d3ee",
      "#e2e8f0",
      "#64748b",
      "#fca5a5",
      "#86efac",
      "#fde047",
      "#93c5fd",
      "#d8b4fe",
      "#67e8f9",
      "#f8fafc",
    ],
  },
  {
    id: "bro_default",
    name: "BroCU Pitch Black",
    subtitle: "Pure AMOLED black",
    bgHex: "#000000",
    surfaceHex: "#08090c",
    elevatedHex: "#12151c",
    fgHex: "#ffffff",
    cursorHex: "#8ae234",
    accentHex: "#8ae234",
    borderHex: "#2a332a",
    ansi16: [
      "#000000",
      "#cc0000",
      "#4e9a06",
      "#c4a000",
      "#3465a4",
      "#75507b",
      "#06989a",
      "#d3d7cf",
      "#555753",
      "#ef2929",
      "#8ae234",
      "#fce94f",
      "#729fcf",
      "#ad7fa8",
      "#34e2e2",
      "#eeeeec",
    ],
  },
  {
    id: "obsidian",
    name: "Obsidian Dark",
    subtitle: "GitHub carbon cyan",
    bgHex: "#0b0e14",
    surfaceHex: "#11161f",
    elevatedHex: "#181f2b",
    fgHex: "#e6edf3",
    cursorHex: "#80deea",
    accentHex: "#58a6ff",
    borderHex: "#2b3545",
    ansi16: [
      "#0b0e14",
      "#f85149",
      "#2ea043",
      "#d29922",
      "#58a6ff",
      "#bc8cff",
      "#39c5cf",
      "#b1bac4",
      "#484f58",
      "#ff7b72",
      "#3fb950",
      "#e3b341",
      "#79c0ff",
      "#d2a8ff",
      "#56d4dd",
      "#ffffff",
    ],
  },
  {
    id: "dracula",
    name: "Dracula",
    subtitle: "Violet & neon pink",
    bgHex: "#282a36",
    surfaceHex: "#21222c",
    elevatedHex: "#313445",
    fgHex: "#f8f8f2",
    cursorHex: "#ff79c6",
    accentHex: "#bd93f9",
    borderHex: "#44475a",
    ansi16: [
      "#21222c",
      "#ff5555",
      "#50fa7b",
      "#f1fa8c",
      "#bd93f9",
      "#ff79c6",
      "#8be9fd",
      "#f8f8f2",
      "#6272a4",
      "#ff6e6e",
      "#69ff94",
      "#ffffa5",
      "#d6acff",
      "#ff92df",
      "#a4ffff",
      "#ffffff",
    ],
  },
  {
    id: "tokyonight",
    name: "Tokyo Night",
    subtitle: "Electric midnight blue",
    bgHex: "#1a1b26",
    surfaceHex: "#16161e",
    elevatedHex: "#24283b",
    fgHex: "#c0caf5",
    cursorHex: "#7aa2f7",
    accentHex: "#7aa2f7",
    borderHex: "#3b4261",
    ansi16: [
      "#15161e",
      "#f7768e",
      "#9ece6a",
      "#e0af68",
      "#7aa2f7",
      "#bb9af7",
      "#7dcfff",
      "#a9b1d6",
      "#414868",
      "#f7768e",
      "#9ece6a",
      "#e0af68",
      "#7aa2f7",
      "#bb9af7",
      "#7dcfff",
      "#c0caf5",
    ],
  },
  {
    id: "gruvbox",
    name: "Gruvbox Dark",
    subtitle: "Warm retro amber",
    bgHex: "#1d2021",
    surfaceHex: "#282828",
    elevatedHex: "#32302f",
    fgHex: "#ebdbb2",
    cursorHex: "#fe8019",
    accentHex: "#fabd2f",
    borderHex: "#504945",
    ansi16: [
      "#282828",
      "#cc241d",
      "#98971a",
      "#d79921",
      "#458588",
      "#b16286",
      "#689d6a",
      "#a89984",
      "#928374",
      "#fb4934",
      "#b8bb26",
      "#fabd2f",
      "#83a598",
      "#d3869b",
      "#8ec07c",
      "#ebdbb2",
    ],
  },
  {
    id: "nord",
    name: "Nord",
    subtitle: "Arctic frost slate",
    bgHex: "#2e3440",
    surfaceHex: "#272c36",
    elevatedHex: "#3b4252",
    fgHex: "#d8dee9",
    cursorHex: "#88c0d0",
    accentHex: "#88c0d0",
    borderHex: "#4c566a",
    ansi16: [
      "#3b4252",
      "#bf616a",
      "#a3be8c",
      "#ebcb8b",
      "#81a1c1",
      "#b48ead",
      "#88c0d0",
      "#e5e9f0",
      "#4c566a",
      "#bf616a",
      "#a3be8c",
      "#ebcb8b",
      "#81a1c1",
      "#b48ead",
      "#8fbcbb",
      "#eceff4",
    ],
  },
  {
    id: "monokai",
    name: "Monokai",
    subtitle: "Vibrant classic syntax",
    bgHex: "#272822",
    surfaceHex: "#1e1f1a",
    elevatedHex: "#34352c",
    fgHex: "#f8f8f2",
    cursorHex: "#f92672",
    accentHex: "#a6e22e",
    borderHex: "#49483e",
    ansi16: [
      "#272822",
      "#f92672",
      "#a6e22e",
      "#f4bf75",
      "#66d9ef",
      "#ae81ff",
      "#a1efe4",
      "#f8f8f2",
      "#75715e",
      "#f92672",
      "#a6e22e",
      "#f4bf75",
      "#66d9ef",
      "#ae81ff",
      "#a1efe4",
      "#f9f8f5",
    ],
  },
  {
    id: "soft_slate",
    name: "Soft Slate",
    subtitle: "Balanced medium slate",
    isLight: false,
    bgHex: "#2b313e",
    surfaceHex: "#242936",
    elevatedHex: "#343b4a",
    fgHex: "#e6edf7",
    cursorHex: "#60a5fa",
    accentHex: "#60a5fa",
    borderHex: "#485266",
    ansi16: [
      "#1e232e",
      "#f87171",
      "#4ade80",
      "#fbbf24",
      "#60a5fa",
      "#c084fc",
      "#38bdf8",
      "#dbe4f0",
      "#64748b",
      "#fca5a5",
      "#86efac",
      "#fde68a",
      "#93c5fd",
      "#d8b4fe",
      "#7dd3fc",
      "#f8fafc",
    ],
  },
  {
    id: "dusk_sage",
    name: "Dusk Sage",
    subtitle: "Warm medium graphite",
    isLight: false,
    bgHex: "#2f3430",
    surfaceHex: "#282d29",
    elevatedHex: "#383f3a",
    fgHex: "#e8ede7",
    cursorHex: "#52b788",
    accentHex: "#52b788",
    borderHex: "#4b554d",
    ansi16: [
      "#232824",
      "#e06c75",
      "#74c69d",
      "#e5c07b",
      "#6ca6cd",
      "#c695c6",
      "#56b6c2",
      "#d8e2d6",
      "#6b756d",
      "#f08a92",
      "#95d5b2",
      "#f0d59b",
      "#8ec0e4",
      "#dab1da",
      "#79cfd9",
      "#f4f7f3",
    ],
  },
  {
    id: "clean_light",
    name: "Clean Daylight",
    subtitle: "Crisp high-contrast light",
    isLight: true,
    bgHex: "#f8fafc",
    surfaceHex: "#f1f5f9",
    elevatedHex: "#ffffff",
    fgHex: "#0f172a",
    cursorHex: "#4f46e5",
    accentHex: "#4f46e5",
    borderHex: "#cbd5e1",
    ansi16: [
      "#0f172a",
      "#dc2626",
      "#16a34a",
      "#ca8a04",
      "#2563eb",
      "#9333ea",
      "#0891b2",
      "#475569",
      "#64748b",
      "#ef4444",
      "#22c55e",
      "#eab308",
      "#3b82f6",
      "#a855f7",
      "#06b6d4",
      "#1e293b",
    ],
  },
  {
    id: "warm_paper",
    name: "Warm Paper",
    subtitle: "Low-glare warm light",
    isLight: true,
    bgHex: "#faf6ee",
    surfaceHex: "#f2ece0",
    elevatedHex: "#fffdf8",
    fgHex: "#24292e",
    cursorHex: "#c26a1b",
    accentHex: "#c26a1b",
    borderHex: "#d8ceb8",
    ansi16: [
      "#24292e",
      "#c93c37",
      "#2f7d4a",
      "#b07412",
      "#2563ab",
      "#7c3aed",
      "#0e7490",
      "#5c5549",
      "#7a7162",
      "#dc4c46",
      "#3b995b",
      "#cc8a1b",
      "#3578c7",
      "#9353f5",
      "#1390b2",
      "#1a1f24",
    ],
  },
];

const HEX6_RE = /^#[0-9a-fA-F]{6}$/;

export function normalizeHexColor(value: string | null | undefined): string | null {
  if (!value) return null;
  const trimmed = value.trim();
  const prefixed = trimmed.startsWith("#") ? trimmed : `#${trimmed}`;
  if (HEX6_RE.test(prefixed)) {
    return prefixed.toLowerCase();
  }
  return null;
}

function hexToRgb(hex: string): [number, number, number] {
  const clean = hex.replace("#", "");
  const n = Number.parseInt(clean, 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

function rgbToHex(r: number, g: number, b: number): string {
  const clamp = (v: number) => Math.max(0, Math.min(255, Math.round(v)));
  return (
    "#" +
    [clamp(r), clamp(g), clamp(b)]
      .map((c) => c.toString(16).padStart(2, "0"))
      .join("")
  );
}

function mixHex(a: string, b: string, ratioB: number): string {
  const t = Math.max(0, Math.min(1, ratioB));
  const [ar, ag, ab] = hexToRgb(a);
  const [br, bg, bb] = hexToRgb(b);
  return rgbToHex(ar + (br - ar) * t, ag + (bg - ag) * t, ab + (bb - ab) * t);
}

function rgbaFromHex(hex: string, alpha: number): string {
  const [r, g, b] = hexToRgb(hex);
  return `rgba(${r}, ${g}, ${b}, ${Math.max(0, Math.min(1, alpha)).toFixed(3)})`;
}

export function normalizeThemeConfig(raw?: Partial<ThemeConfig> | null): ThemeConfig {
  const presetId =
    raw?.preset && TERMON_THEMES.some((t) => t.id === raw.preset)
      ? raw.preset
      : DEFAULT_THEME_CONFIG.preset;
  const fontSizeRaw = typeof raw?.font_size === "number" ? raw.font_size : DEFAULT_THEME_CONFIG.font_size;
  const opacityRaw =
    typeof raw?.window_opacity_pct === "number"
      ? raw.window_opacity_pct
      : DEFAULT_THEME_CONFIG.window_opacity_pct;

  return {
    preset: presetId,
    font_size: Math.max(10, Math.min(28, Math.round(fontSizeRaw))),
    ui_transparency_pct: 0,
    window_opacity_pct: Math.max(0, Math.min(100, Math.round(opacityRaw))),
    sync_text_to_border: Boolean(raw?.sync_text_to_border),
    ui_border_hex: normalizeHexColor(raw?.ui_border_hex),
    ui_text_hex: normalizeHexColor(raw?.ui_text_hex),
    term_bg_hex: normalizeHexColor(raw?.term_bg_hex),
    term_fg_hex: normalizeHexColor(raw?.term_fg_hex),
    term_cursor_hex: normalizeHexColor(raw?.term_cursor_hex),
  };
}

export function getThemePaletteById(id: string): ThemePalette {
  return TERMON_THEMES.find((t) => t.id === id) ?? TERMON_THEMES[0];
}

export interface ResolvedTheme {
  palette: ThemePalette;
  config: ThemeConfig;
  effectiveColors: {
    termBg: string;
    termFg: string;
    termCursor: string;
    uiBorder: string;
    uiText: string;
    accent: string;
  };
  xtermTheme: ITheme;
  cssVars: Record<string, string>;
}

export function resolveTheme(raw?: Partial<ThemeConfig> | null): ResolvedTheme {
  const config = normalizeThemeConfig(raw);
  const palette = getThemePaletteById(config.preset);

  const termBg = config.term_bg_hex ?? palette.bgHex;
  const termFg = config.term_fg_hex ?? palette.fgHex;
  const termCursor = config.term_cursor_hex ?? palette.cursorHex;
  const uiBorder = config.ui_border_hex ?? palette.borderHex;
  const uiText = config.sync_text_to_border
    ? uiBorder
    : (config.ui_text_hex ?? palette.fgHex);
  const accent = config.ui_border_hex ?? palette.accentHex;

  // Keep UI chrome surfaces solid relative to window opacity (UI chrome transparency is fixed at 0%)
  const surface = config.term_bg_hex
    ? mixHex(termBg, palette.isLight ? "#000000" : "#ffffff", palette.isLight ? 0.04 : 0.04)
    : palette.surfaceHex;
  const elevated = config.term_bg_hex
    ? mixHex(termBg, palette.isLight ? "#000000" : "#ffffff", palette.isLight ? 0.08 : 0.08)
    : palette.elevatedHex;

  const hover = mixHex(elevated, termFg, palette.isLight ? 0.06 : 0.08);
  const active = mixHex(elevated, accent, 0.16);
  const borderSubtle = rgbaFromHex(uiBorder, 0.65);
  const borderStrong = rgbaFromHex(uiBorder, 1);
  const textSecondary = mixHex(uiText, termBg, 0.28);
  const textMuted = mixHex(uiText, termBg, 0.48);

  // Real desktop window translucency when window_opacity_pct < 100
  const winAlpha = config.window_opacity_pct / 100;
  const isTranslucentWindow = config.window_opacity_pct < 100;
  const effectiveBgBase = isTranslucentWindow ? rgbaFromHex(termBg, winAlpha) : termBg;
  const effectiveSurface = isTranslucentWindow
    ? rgbaFromHex(surface, Math.min(1, winAlpha + 0.06))
    : surface;
  const effectiveElevated = isTranslucentWindow
    ? rgbaFromHex(elevated, Math.min(1, winAlpha + 0.12))
    : elevated;

  const cssVars: Record<string, string> = {
    "--bg-base": effectiveBgBase,
    "--bg-surface": effectiveSurface,
    "--bg-elevated": effectiveElevated,
    "--bg-hover": hover,
    "--bg-active": active,
    "--border-subtle": borderSubtle,
    "--border-strong": borderStrong,
    "--text-primary": uiText,
    "--text-secondary": textSecondary,
    "--text-muted": textMuted,
    "--accent": accent,
    "--accent-soft": rgbaFromHex(accent, palette.isLight ? 0.14 : 0.18),
    "--accent-border": rgbaFromHex(accent, 0.55),
    "--success": palette.ansi16[10],
    "--warning": palette.ansi16[11],
    "--danger": palette.ansi16[9],
  };

  const xtermTheme: ITheme = {
    background: isTranslucentWindow ? rgbaFromHex(termBg, 0) : termBg,
    foreground: termFg,
    cursor: termCursor,
    cursorAccent: termBg,
    selectionBackground: rgbaFromHex(accent, 0.35),
    black: palette.ansi16[0],
    red: palette.ansi16[1],
    green: palette.ansi16[2],
    yellow: palette.ansi16[3],
    blue: palette.ansi16[4],
    magenta: palette.ansi16[5],
    cyan: palette.ansi16[6],
    white: palette.ansi16[7],
    brightBlack: palette.ansi16[8],
    brightRed: palette.ansi16[9],
    brightGreen: palette.ansi16[10],
    brightYellow: palette.ansi16[11],
    brightBlue: palette.ansi16[12],
    brightMagenta: palette.ansi16[13],
    brightCyan: palette.ansi16[14],
    brightWhite: palette.ansi16[15],
  };

  return {
    palette,
    config,
    effectiveColors: {
      termBg,
      termFg,
      termCursor,
      uiBorder,
      uiText,
      accent,
    },
    xtermTheme,
    cssVars,
  };
}

export function applyThemeToDocument(raw?: Partial<ThemeConfig> | null): ResolvedTheme {
  const resolved = resolveTheme(raw);
  if (typeof document !== "undefined" && document.documentElement) {
    const root = document.documentElement;
    for (const [key, value] of Object.entries(resolved.cssVars)) {
      root.style.setProperty(key, value);
    }
    root.dataset.themeMode = resolved.palette.isLight ? "light" : "dark";
    root.style.colorScheme = resolved.palette.isLight ? "light" : "dark";
  }
  return resolved;
}
