import { useCallback, useEffect, useMemo, useState } from "react";
import {
  ipc,
  writeClipboardText,
  type Config,
  type DefaultTerminalStatus,
  type StartupMode,
  type ThemeConfig,
} from "../lib/ipc";
import {
  DEFAULT_THEME_CONFIG,
  normalizeHexColor,
  normalizeThemeConfig,
  resolveTheme,
  TERMON_THEMES,
  type ThemePalette,
} from "../lib/themes";

export type SettingsPlatform = "linux" | "macos" | "windows";
export type SettingsSection = "appearance" | "general" | "shortcuts" | "about";

const TERMON_VERSION = "0.1.0";
const DEVELOPER_HANDLE = "localhost-server";
const TERMON_GITHUB_URL = "https://github.com/localhost-server/Termon";
const TERMON_RELEASES_URL = "https://github.com/localhost-server/Termon/releases";
const TERMON_ISSUES_URL = "https://github.com/localhost-server/Termon/issues";
const DEVELOPER_GITHUB_URL = "https://github.com/localhost-server";
const BROCODE_GITHUB_URL = "https://github.com/localhost-server/brocode-linux";
const TORGRID_GITHUB_URL = "https://github.com/localhost-server/TorGrid";
const KOFI_SUPPORT_URL = "https://ko-fi.com/kaliansh";
const BTC_SUPPORT_ADDRESS = "12ED71no1Xxs7k6DXEpXTexakyisvhtGXf";
const ERC20_SUPPORT_ADDRESS = "0x9d7fa4d4b1daad6464d64851fa021f49f6e54836";

const BTC_QR_MATRIX: readonly string[] = [
  "11111110000111110011101111111",
  "10000010001111111011101000001",
  "10111010100011010100101011101",
  "10111010111010110010101011101",
  "10111010101110011010001011101",
  "10000010111000000001101000001",
  "11111110101010101010101111111",
  "00000000101000101100000000000",
  "10111110001000000110101111100",
  "10010100111101110110100101110",
  "11001111010011110000101011100",
  "00001101010011010100000100011",
  "11110010010110101100011011000",
  "01101001100010010011111100010",
  "00110110100010001000101110010",
  "00100001100110110100010011000",
  "01011011100100010110001001100",
  "10101100011101101010100100001",
  "10111011001001111001111111001",
  "10111100110111011100100010111",
  "10011110110100101000111111110",
  "00000000111010010111100010110",
  "11111110000010011000101011010",
  "10000010100000110100100010101",
  "10111010110100011000111111110",
  "10111010101100111101010001110",
  "10111010110100101010000110010",
  "10000010000000010100110111111",
  "11111110110100110111000110010",
];

const ERC20_QR_MATRIX: readonly string[] = [
  "11111110010100001001001111111",
  "10000010011000110000001000001",
  "10111010110100101011101011101",
  "10111010110010011110101011101",
  "10111010110010100101001011101",
  "10000010101100010010001000001",
  "11111110101010101010101111111",
  "00000000110010001010100000000",
  "10111110011000010110001111100",
  "01000000110010101001111111011",
  "10000111001001111000000110000",
  "11011100010000010000110010000",
  "01011010110101001110100101111",
  "00110101111110000001011011001",
  "11001111110110110010010001110",
  "10001000001110011001100011010",
  "10000010000000111100100000111",
  "11010101101101000011011111001",
  "10110010000000010100010010100",
  "10000000001000001010100111010",
  "10110111011000010100111110110",
  "00000000110111001011100010001",
  "11111110001001111011101011010",
  "10000010110101010000100010000",
  "10111010101000111110111111100",
  "10111010111110000000100101011",
  "10111010111010110011011010010",
  "10000010000111100011100011010",
  "11111110110011111110010110100",
];

function WalletQrSvg({ matrix, label }: { matrix: readonly string[]; label: string }) {
  const size = matrix.length;
  const quiet = 2;
  const viewBoxSize = size + quiet * 2;
  return (
    <svg
      className="settings-about-qr"
      viewBox={`0 0 ${viewBoxSize} ${viewBoxSize}`}
      role="img"
      aria-label={label}
      shapeRendering="crispEdges"
    >
      <rect width={viewBoxSize} height={viewBoxSize} fill="#ffffff" rx={1} />
      {matrix.map((row, y) =>
        Array.from(row).map((cell, x) =>
          cell === "1" ? (
            <rect
              key={`${x}-${y}`}
              x={x + quiet}
              y={y + quiet}
              width={1}
              height={1}
              fill="#000000"
            />
          ) : null,
        ),
      )}
    </svg>
  );
}

export interface ShellPreset {
  label: string;
  path: string;
}

export interface SettingsTabProps {
  config: Config;
  /** Platform override for shell presets (auto-detected if omitted). */
  platform?: SettingsPlatform;
  /** Optional custom list of shell presets. */
  shellPresets?: ShellPreset[];
  /** Optional initial section to display (defaults to `"appearance"`). */
  initialSection?: SettingsSection;
  /** Called immediately whenever any setting changes. Defaults to `ipc.updateConfig`. */
  onUpdateConfig?: (config: Config) => void | Promise<Config | void>;
  /** Called when clicking "Open config.toml". Defaults to `ipc.openConfigFile`. */
  onOpenConfigFile?: () => void | Promise<void>;
  /** Optional override for inspecting default-terminal status (used in tests). */
  onGetDefaultTerminalStatus?: () => Promise<DefaultTerminalStatus>;
  /** Optional override for setting Termon as default terminal (used in tests). */
  onSetDefaultTerminal?: () => Promise<DefaultTerminalStatus>;
  /** Optional override for opening external http(s) URLs (used in tests). */
  onOpenExternalUrl?: (url: string) => void | Promise<void>;
  /** Optional handler to close the Settings tab. */
  onClose?: () => void;
}

const CUSTOM_SHELL_VALUE = "__custom__";

const POSIX_SHELL_PRESETS: ShellPreset[] = [
  { label: "Zsh (/bin/zsh)", path: "/bin/zsh" },
  { label: "Bash (/bin/bash)", path: "/bin/bash" },
  { label: "Fish (/usr/bin/fish)", path: "/usr/bin/fish" },
  { label: "POSIX sh (/bin/sh)", path: "/bin/sh" },
];

const WINDOWS_SHELL_PRESETS: ShellPreset[] = [
  { label: "PowerShell 7 (pwsh.exe)", path: "pwsh.exe" },
  { label: "Windows PowerShell (powershell.exe)", path: "powershell.exe" },
  { label: "Command Prompt (cmd.exe)", path: "cmd.exe" },
  { label: "Git Bash", path: "C:\\Program Files\\Git\\bin\\bash.exe" },
  { label: "WSL (wsl.exe)", path: "wsl.exe" },
];

export function detectSettingsPlatform(): SettingsPlatform {
  if (typeof navigator === "undefined") return "linux";
  const raw = `${navigator.platform ?? ""} ${navigator.userAgent ?? ""}`.toLowerCase();
  if (raw.includes("win")) return "windows";
  if (raw.includes("mac")) return "macos";
  return "linux";
}

export function getDefaultShellPresets(platform: SettingsPlatform): ShellPreset[] {
  return platform === "windows" ? WINDOWS_SHELL_PRESETS : POSIX_SHELL_PRESETS;
}

interface ColorRowProps {
  id: string;
  label: string;
  hint?: string;
  valueHex: string;
  onChange: (hex: string) => void;
}

function ColorPickerRow({ id, label, hint, valueHex, onChange }: ColorRowProps) {
  const [draft, setDraft] = useState(valueHex.toUpperCase());

  useEffect(() => {
    setDraft(valueHex.toUpperCase());
  }, [valueHex]);

  const commitDraft = (raw: string) => {
    const normalized = normalizeHexColor(raw);
    if (normalized) {
      onChange(normalized);
      setDraft(normalized.toUpperCase());
    } else {
      setDraft(valueHex.toUpperCase());
    }
  };

  return (
    <div className="settings-color-row">
      <div className="settings-color-row__info">
        <label htmlFor={id} className="settings-color-row__label">
          {label}
        </label>
        {hint && <span className="settings-color-row__hint">{hint}</span>}
      </div>
      <div className="settings-color-row__controls">
        <input
          id={`${id}-hex`}
          type="text"
          className="settings-hex-input"
          aria-label={`${label} hex`}
          value={draft}
          maxLength={7}
          spellCheck={false}
          onChange={(e) => {
            const next = e.target.value;
            setDraft(next);
            const valid = normalizeHexColor(next);
            if (valid) {
              onChange(valid);
            }
          }}
          onBlur={(e) => commitDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              commitDraft(draft);
            }
          }}
        />
        <input
          id={id}
          type="color"
          className="settings-color-swatch"
          aria-label={label}
          value={valueHex}
          onChange={(e) => onChange(e.target.value.toLowerCase())}
        />
      </div>
    </div>
  );
}

export function SettingsTab({
  config,
  platform,
  shellPresets,
  initialSection = "appearance",
  onUpdateConfig,
  onOpenConfigFile,
  onGetDefaultTerminalStatus,
  onSetDefaultTerminal,
  onOpenExternalUrl,
  onClose,
}: SettingsTabProps) {
  const resolvedPlatform = platform ?? detectSettingsPlatform();
  const presets = useMemo(
    () => shellPresets ?? getDefaultShellPresets(resolvedPlatform),
    [shellPresets, resolvedPlatform],
  );
  const isPresetShell = useMemo(
    () => presets.some((preset) => preset.path === config.shell),
    [presets, config.shell],
  );

  const [activeSection, setActiveSection] = useState<SettingsSection>(initialSection);
  const [usingCustomShell, setUsingCustomShell] = useState<boolean>(!isPresetShell);
  const [customShellInput, setCustomShellInput] = useState<string>(config.shell);
  const [graceInput, setGraceInput] = useState<string>(String(config.undo_grace_secs));
  const [defaultTermStatus, setDefaultTermStatus] = useState<DefaultTerminalStatus | null>(null);
  const [settingDefaultTerm, setSettingDefaultTerm] = useState<boolean>(false);
  const [defaultTermError, setDefaultTermError] = useState<string | null>(null);
  const [selectedCrypto, setSelectedCrypto] = useState<"btc" | "erc20">("btc");
  const [copiedWallet, setCopiedWallet] = useState<"btc" | "erc20" | null>(null);

  const themeConfig = useMemo(() => normalizeThemeConfig(config.theme), [config.theme]);
  const resolvedTheme = useMemo(() => resolveTheme(themeConfig), [themeConfig]);

  useEffect(() => {
    setUsingCustomShell(!presets.some((preset) => preset.path === config.shell));
    setCustomShellInput(config.shell);
  }, [config.shell, presets]);

  useEffect(() => {
    setGraceInput(String(config.undo_grace_secs));
  }, [config.undo_grace_secs]);

  useEffect(() => {
    let cancelled = false;
    setDefaultTermError(null);
    const fetcher = onGetDefaultTerminalStatus ?? ipc.getDefaultTerminalStatus;
    void Promise.resolve(fetcher())
      .then((status) => {
        if (!cancelled) {
          setDefaultTermStatus(status);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setDefaultTermStatus(null);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [onGetDefaultTerminalStatus]);

  const applyConfigUpdate = useCallback(
    (patch: Partial<Config>) => {
      const next: Config = { ...config, ...patch };
      const saver = onUpdateConfig ?? ipc.updateConfig;
      void Promise.resolve(saver(next)).catch(() => {
        // Ignore transient config write errors
      });
    },
    [config, onUpdateConfig],
  );

  const applyThemeUpdate = useCallback(
    (patch: Partial<ThemeConfig>) => {
      const nextTheme = normalizeThemeConfig({ ...themeConfig, ...patch });
      applyConfigUpdate({ theme: nextTheme });
    },
    [themeConfig, applyConfigUpdate],
  );

  const handleSelectPalette = useCallback(
    (palette: ThemePalette) => {
      applyThemeUpdate({
        preset: palette.id,
        ui_border_hex: null,
        ui_text_hex: null,
        term_bg_hex: null,
        term_fg_hex: null,
        term_cursor_hex: null,
      });
    },
    [applyThemeUpdate],
  );

  const handleResetAppearance = useCallback(() => {
    applyConfigUpdate({ theme: { ...DEFAULT_THEME_CONFIG } });
  }, [applyConfigUpdate]);

  const handleSetDefaultTerminal = useCallback(async () => {
    if (settingDefaultTerm) return;
    setSettingDefaultTerm(true);
    setDefaultTermError(null);
    try {
      const setter = onSetDefaultTerminal ?? ipc.setAsDefaultTerminal;
      const status = await setter();
      setDefaultTermStatus(status);
    } catch (err) {
      setDefaultTermError(
        err instanceof Error ? err.message : "Failed to register Termon as default terminal",
      );
    } finally {
      setSettingDefaultTerm(false);
    }
  }, [onSetDefaultTerminal, settingDefaultTerm]);

  const handleShellSelectChange = (value: string) => {
    if (value === CUSTOM_SHELL_VALUE) {
      setUsingCustomShell(true);
      setCustomShellInput(config.shell);
      return;
    }
    setUsingCustomShell(false);
    setCustomShellInput(value);
    if (value !== config.shell) {
      applyConfigUpdate({ shell: value });
    }
  };

  const commitCustomShell = () => {
    const trimmed = customShellInput.trim();
    if (!trimmed) {
      setCustomShellInput(config.shell);
      return;
    }
    if (trimmed !== config.shell) {
      applyConfigUpdate({ shell: trimmed });
    }
  };

  const handleStartupModeChange = (mode: StartupMode) => {
    if (mode === config.startup_mode) return;
    applyConfigUpdate({ startup_mode: mode });
  };

  const handleGraceChange = (raw: string) => {
    setGraceInput(raw);
    if (raw.trim() === "") return;
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) return;
    const clamped = Math.max(0, Math.min(300, Math.round(parsed)));
    if (clamped !== config.undo_grace_secs) {
      applyConfigUpdate({ undo_grace_secs: clamped });
    }
  };

  const handleGraceBlur = () => {
    const parsed = Number(graceInput);
    const clamped = Number.isFinite(parsed)
      ? Math.max(0, Math.min(300, Math.round(parsed)))
      : config.undo_grace_secs;
    setGraceInput(String(clamped));
    if (clamped !== config.undo_grace_secs) {
      applyConfigUpdate({ undo_grace_secs: clamped });
    }
  };

  const handleOpenConfig = () => {
    const opener = onOpenConfigFile ?? ipc.openConfigFile;
    void Promise.resolve(opener()).catch(() => {
      // Ignore transient open errors
    });
  };

  const handleOpenUrl = (url: string) => {
    const opener = onOpenExternalUrl ?? ipc.openExternalUrl;
    void Promise.resolve(opener(url)).catch(() => {
      // Ignore OS browser opener errors
    });
  };

  const handleCopyWallet = (kind: "btc" | "erc20") => {
    const addr = kind === "btc" ? BTC_SUPPORT_ADDRESS : ERC20_SUPPORT_ADDRESS;
    void writeClipboardText(addr)
      .then(() => {
        setCopiedWallet(kind);
        window.setTimeout(() => {
          setCopiedWallet((prev) => (prev === kind ? null : prev));
        }, 2000);
      })
      .catch(() => {
        // Ignore clipboard errors in restricted environments
      });
  };

  const selectValue = usingCustomShell ? CUSTOM_SHELL_VALUE : config.shell;
  const hasCustomColorOverrides =
    themeConfig.ui_border_hex !== null ||
    themeConfig.ui_text_hex !== null ||
    themeConfig.term_bg_hex !== null ||
    themeConfig.term_fg_hex !== null ||
    themeConfig.term_cursor_hex !== null;

  return (
    <div className="settings-tab" aria-label="Settings">
      <aside className="settings-tab__nav" aria-label="Settings sections">
        <div className="settings-tab__nav-header">
          <h1 className="settings-tab__brand">Settings</h1>
          <span className="settings-tab__subtitle">Termon preferences</span>
        </div>

        <nav className="settings-tab__nav-list">
          <button
            type="button"
            className={`settings-nav-item${activeSection === "appearance" ? " settings-nav-item--active" : ""}`}
            aria-current={activeSection === "appearance" ? "page" : undefined}
            onClick={() => setActiveSection("appearance")}
          >
            <span className="settings-nav-item__icon" aria-hidden="true">
              ◐
            </span>
            <span>Appearance &amp; Theme</span>
          </button>

          <button
            type="button"
            className={`settings-nav-item${activeSection === "general" ? " settings-nav-item--active" : ""}`}
            aria-current={activeSection === "general" ? "page" : undefined}
            onClick={() => setActiveSection("general")}
          >
            <span className="settings-nav-item__icon" aria-hidden="true">
              ⚙
            </span>
            <span>General &amp; Shell</span>
          </button>

          <button
            type="button"
            className={`settings-nav-item${activeSection === "shortcuts" ? " settings-nav-item--active" : ""}`}
            aria-current={activeSection === "shortcuts" ? "page" : undefined}
            onClick={() => setActiveSection("shortcuts")}
          >
            <span className="settings-nav-item__icon" aria-hidden="true">
              ⌨
            </span>
            <span>Shortcuts</span>
          </button>

          <button
            type="button"
            className={`settings-nav-item${activeSection === "about" ? " settings-nav-item--active" : ""}`}
            aria-current={activeSection === "about" ? "page" : undefined}
            onClick={() => setActiveSection("about")}
          >
            <span className="settings-nav-item__icon" aria-hidden="true">
              ℹ
            </span>
            <span>About</span>
          </button>
        </nav>

        <div className="settings-tab__nav-footer">
          <button
            type="button"
            className="btn btn--secondary settings-tab__config-btn"
            onClick={handleOpenConfig}
          >
            Open config.toml
          </button>
          {onClose && (
            <button
              type="button"
              className="settings-tab__close-link"
              aria-label="Close Settings"
              onClick={onClose}
            >
              Close tab
            </button>
          )}
        </div>
      </aside>

      <div className="settings-tab__content">
        {activeSection === "appearance" && (
          <section className="settings-section" aria-label="Appearance and Theme">
            <header className="settings-section__header">
              <div>
                <h2 className="settings-section__title">Appearance &amp; Theme</h2>
                <p className="settings-section__desc">
                  Customize terminal palettes, interface colors, window opacity, and font size.
                  Changes apply live across all open tabs.
                </p>
              </div>
              <button
                type="button"
                className="btn btn--secondary"
                onClick={handleResetAppearance}
              >
                Reset Appearance
              </button>
            </header>

            {/* Live Preview Strip (inspired by BroCode Terminal StyleSettingsDialog) */}
            <div
              className="settings-preview"
              aria-label="Live theme preview"
              style={{
                backgroundColor: resolvedTheme.effectiveColors.termBg,
                borderColor: resolvedTheme.cssVars["--border-strong"],
              }}
            >
              <div
                className="settings-preview__tabbar"
                style={{
                  backgroundColor: resolvedTheme.cssVars["--bg-surface"],
                  borderBottomColor: resolvedTheme.cssVars["--border-subtle"],
                }}
              >
                <span
                  className="settings-preview__tab settings-preview__tab--active"
                  style={{
                    backgroundColor: resolvedTheme.cssVars["--bg-elevated"],
                    borderColor: resolvedTheme.cssVars["--border-strong"],
                    color: resolvedTheme.effectiveColors.uiText,
                  }}
                >
                  termon
                </span>
                <span
                  className="settings-preview__tab"
                  style={{ color: resolvedTheme.cssVars["--text-secondary"] }}
                >
                  projects
                </span>
                <span
                  className="settings-preview__plus"
                  style={{ color: resolvedTheme.effectiveColors.uiText }}
                >
                  +
                </span>
              </div>
              <div
                className="settings-preview__body"
                style={{
                  color: resolvedTheme.effectiveColors.termFg,
                  fontSize: `${Math.min(18, Math.max(11, themeConfig.font_size))}px`,
                }}
              >
                <div className="settings-preview__line">
                  <span style={{ color: resolvedTheme.palette.ansi16[10] }}>dev@kali</span>
                  <span> </span>
                  <span style={{ color: resolvedTheme.palette.ansi16[12] }}>~/projects/termon</span>
                  <span> </span>
                  <span style={{ color: resolvedTheme.palette.ansi16[14] }}>(main)</span>
                  <span>&gt; </span>
                  <span style={{ color: resolvedTheme.palette.ansi16[11] }}>cargo</span>
                  <span> build --release</span>
                </div>
                <div className="settings-preview__line">
                  <span style={{ color: resolvedTheme.palette.ansi16[2] }}>   Compiling</span>
                  <span> termon v0.1.0 </span>
                  <span style={{ color: resolvedTheme.palette.ansi16[13] }}>[optimized]</span>
                </div>
                <div className="settings-preview__line">
                  <span style={{ color: resolvedTheme.palette.ansi16[10] }}>dev@kali</span>
                  <span> </span>
                  <span style={{ color: resolvedTheme.palette.ansi16[12] }}>~/projects/termon</span>
                  <span>&gt; </span>
                  <span
                    className="settings-preview__cursor"
                    style={{ backgroundColor: resolvedTheme.effectiveColors.termCursor }}
                  >
                    &nbsp;
                  </span>
                </div>
              </div>
            </div>

            {/* 1. Terminal & UI Palette Presets */}
            <div className="settings-card">
              <div className="settings-card__header">
                <h3 className="settings-card__title">Theme Palettes</h3>
                <span className="settings-card__meta">
                  {resolvedTheme.palette.name}
                  {hasCustomColorOverrides ? " (customized)" : ""}
                </span>
              </div>

              <div className="settings-palette-grid" role="radiogroup" aria-label="Theme palettes">
                {TERMON_THEMES.map((palette) => {
                  const selected = palette.id === themeConfig.preset && !hasCustomColorOverrides;
                  const isCurrentPreset = palette.id === themeConfig.preset;
                  return (
                    <button
                      key={palette.id}
                      type="button"
                      role="radio"
                      aria-checked={isCurrentPreset}
                      className={`settings-palette-card${selected ? " settings-palette-card--selected" : isCurrentPreset ? " settings-palette-card--active" : ""}`}
                      onClick={() => handleSelectPalette(palette)}
                    >
                      <div
                        className="settings-palette-card__preview"
                        style={{
                          backgroundColor: palette.bgHex,
                          borderColor: palette.borderHex,
                        }}
                      >
                        <div className="settings-palette-card__swatches">
                          {[
                            palette.ansi16[1],
                            palette.ansi16[2],
                            palette.ansi16[3],
                            palette.ansi16[4],
                            palette.ansi16[5],
                            palette.ansi16[6],
                          ].map((hex, idx) => (
                            <span
                              key={`${palette.id}-sw-${idx}`}
                              className="settings-palette-card__dot"
                              style={{ backgroundColor: hex }}
                            />
                          ))}
                        </div>
                        <span
                          className="settings-palette-card__prompt"
                          style={{ color: palette.cursorHex }}
                        >
                          &gt;_
                        </span>
                      </div>
                      <div className="settings-palette-card__meta">
                        <span className="settings-palette-card__name">{palette.name}</span>
                        <span className="settings-palette-card__sub">{palette.subtitle}</span>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>

            {/* 2. Font Size & Window Opacity */}
            <div className="settings-card">
              <h3 className="settings-card__title">Typography &amp; Interface</h3>

              <div className="settings-control-row">
                <div className="settings-control-row__info">
                  <span className="settings-control-row__label">
                    Terminal Font Size: <strong>{themeConfig.font_size}px</strong>
                  </span>
                  <span className="settings-control-row__hint">
                    Applies immediately and re-fits all open terminal panes (10px – 28px).
                  </span>
                </div>
                <div className="settings-stepper">
                  <button
                    type="button"
                    className="btn btn--secondary settings-stepper__btn"
                    aria-label="Decrease font size"
                    disabled={themeConfig.font_size <= 10}
                    onClick={() =>
                      applyThemeUpdate({ font_size: Math.max(10, themeConfig.font_size - 1) })
                    }
                  >
                    A-
                  </button>
                  <button
                    type="button"
                    className="btn btn--secondary settings-stepper__btn"
                    aria-label="Increase font size"
                    disabled={themeConfig.font_size >= 28}
                    onClick={() =>
                      applyThemeUpdate({ font_size: Math.min(28, themeConfig.font_size + 1) })
                    }
                  >
                    A+
                  </button>
                </div>
              </div>

              <div className="settings-divider" />

              <div className="settings-control-row">
                <div className="settings-control-row__info">
                  <label htmlFor="settings-opacity-range" className="settings-control-row__label">
                    Window Opacity: <strong>{themeConfig.window_opacity_pct}%</strong>
                  </label>
                  <span className="settings-control-row__hint">
                    {themeConfig.window_opacity_pct >= 100
                      ? "100% solid window (full WebGL GPU rendering)."
                      : "See-through desktop glass — windows behind Termon show through while text stays crisp."}
                  </span>
                </div>
                <div className="settings-stepper">
                  <button
                    type="button"
                    className="btn btn--secondary settings-stepper__btn"
                    aria-label="Decrease window opacity"
                    disabled={themeConfig.window_opacity_pct <= 0}
                    onClick={() =>
                      applyThemeUpdate({
                        window_opacity_pct: Math.max(0, themeConfig.window_opacity_pct - 5),
                      })
                    }
                  >
                    -5%
                  </button>
                  <input
                    id="settings-opacity-range"
                    type="range"
                    min={0}
                    max={100}
                    step={5}
                    className="settings-range"
                    style={{
                      background: `linear-gradient(to right, var(--accent) 0%, var(--accent) ${themeConfig.window_opacity_pct}%, var(--border-strong) ${themeConfig.window_opacity_pct}%, var(--border-strong) 100%)`,
                    }}
                    value={themeConfig.window_opacity_pct}
                    onChange={(e) =>
                      applyThemeUpdate({ window_opacity_pct: Number(e.target.value) })
                    }
                  />
                  <button
                    type="button"
                    className="btn btn--secondary settings-stepper__btn"
                    aria-label="Increase window opacity"
                    disabled={themeConfig.window_opacity_pct >= 100}
                    onClick={() =>
                      applyThemeUpdate({
                        window_opacity_pct: Math.min(100, themeConfig.window_opacity_pct + 5),
                      })
                    }
                  >
                    +5%
                  </button>
                </div>
              </div>
            </div>

            {/* 3. Custom Interface & Terminal Colors (BroCode Style) */}
            <div className="settings-card">
              <h3 className="settings-card__title">Custom Colors</h3>

              <label className="settings-checkbox-row">
                <input
                  type="checkbox"
                  checked={themeConfig.sync_text_to_border}
                  onChange={(e) =>
                    applyThemeUpdate({ sync_text_to_border: e.target.checked })
                  }
                />
                <div className="settings-checkbox-row__text">
                  <span className="settings-control-row__label">Match Text &amp; Border Color</span>
                  <span className="settings-control-row__hint">
                    {themeConfig.sync_text_to_border
                      ? `Single unified interface color (${resolvedTheme.effectiveColors.uiBorder.toUpperCase()})`
                      : "Pick UI border/accent and UI text colors separately"}
                  </span>
                </div>
              </label>

              <div className="settings-color-list">
                {themeConfig.sync_text_to_border ? (
                  <ColorPickerRow
                    id="settings-color-both"
                    label="Border & UI Text Color"
                    hint="Unified color for tab borders, accents, and UI labels"
                    valueHex={resolvedTheme.effectiveColors.uiBorder}
                    onChange={(hex) =>
                      applyThemeUpdate({ ui_border_hex: hex, ui_text_hex: hex })
                    }
                  />
                ) : (
                  <>
                    <ColorPickerRow
                      id="settings-color-border"
                      label="UI Border & Accent Color"
                      hint="Active tab borders, focus rings, and highlights"
                      valueHex={resolvedTheme.effectiveColors.uiBorder}
                      onChange={(hex) => applyThemeUpdate({ ui_border_hex: hex })}
                    />
                    <ColorPickerRow
                      id="settings-color-ui-text"
                      label="UI Text Color"
                      hint="Tab labels, headers, and sidebar text"
                      valueHex={resolvedTheme.effectiveColors.uiText}
                      onChange={(hex) => applyThemeUpdate({ ui_text_hex: hex })}
                    />
                  </>
                )}

                <div className="settings-divider" />

                <ColorPickerRow
                  id="settings-color-term-bg"
                  label="Terminal Background"
                  hint="Primary canvas background behind terminal output"
                  valueHex={resolvedTheme.effectiveColors.termBg}
                  onChange={(hex) => applyThemeUpdate({ term_bg_hex: hex })}
                />
                <ColorPickerRow
                  id="settings-color-term-fg"
                  label="Terminal Text"
                  hint="Default foreground color for shell output"
                  valueHex={resolvedTheme.effectiveColors.termFg}
                  onChange={(hex) => applyThemeUpdate({ term_fg_hex: hex })}
                />
                <ColorPickerRow
                  id="settings-color-term-cursor"
                  label="Cursor & Prompt Accent"
                  hint="Terminal cursor block and prompt highlight"
                  valueHex={resolvedTheme.effectiveColors.termCursor}
                  onChange={(hex) => applyThemeUpdate({ term_cursor_hex: hex })}
                />
              </div>
            </div>
          </section>
        )}

        {activeSection === "general" && (
          <section className="settings-section" aria-label="General and Shell">
            <header className="settings-section__header">
              <div>
                <h2 className="settings-section__title">General &amp; Shell</h2>
                <p className="settings-section__desc">
                  Configure your default shell, startup session restore behavior, and OS terminal
                  registration.
                </p>
              </div>
            </header>

            <div className="settings-card">
              <div className="settings-field">
                <label className="settings-control-row__label" htmlFor="settings-shell-select">
                  Default Shell
                </label>
                <span className="settings-control-row__hint">
                  Used when opening new tabs and split panes.
                </span>
                <select
                  id="settings-shell-select"
                  className="settings-select"
                  value={selectValue}
                  onChange={(e) => handleShellSelectChange(e.target.value)}
                >
                  {presets.map((preset) => (
                    <option key={preset.path} value={preset.path}>
                      {preset.label}
                    </option>
                  ))}
                  <option value={CUSTOM_SHELL_VALUE}>Custom path…</option>
                </select>

                {usingCustomShell && (
                  <div className="settings-custom-shell">
                    <input
                      type="text"
                      className="settings-text-input"
                      aria-label="Custom shell path"
                      placeholder={
                        resolvedPlatform === "windows"
                          ? "C:\\Program Files\\PowerShell\\7\\pwsh.exe"
                          : "/usr/local/bin/fish"
                      }
                      value={customShellInput}
                      onChange={(e) => setCustomShellInput(e.target.value)}
                      onBlur={commitCustomShell}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          commitCustomShell();
                        }
                      }}
                    />
                    <button
                      type="button"
                      className="btn btn--secondary"
                      onClick={commitCustomShell}
                    >
                      Apply
                    </button>
                  </div>
                )}
              </div>

              <div className="settings-divider" />

              <div className="settings-control-row">
                <div className="settings-control-row__info">
                  <span className="settings-control-row__label">Startup Mode</span>
                  <span className="settings-control-row__hint">
                    Choose whether launching Termon starts fresh or restores your previous tabs.
                  </span>
                </div>
                <div
                  className="settings-segmented"
                  role="radiogroup"
                  aria-label="Startup Mode"
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={config.startup_mode === "fresh_tab"}
                    className={`settings-segmented__btn${
                      config.startup_mode === "fresh_tab" ? " settings-segmented__btn--active" : ""
                    }`}
                    onClick={() => handleStartupModeChange("fresh_tab")}
                  >
                    Fresh Tab
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={config.startup_mode === "restore_last_session"}
                    className={`settings-segmented__btn${
                      config.startup_mode === "restore_last_session"
                        ? " settings-segmented__btn--active"
                        : ""
                    }`}
                    onClick={() => handleStartupModeChange("restore_last_session")}
                  >
                    Restore Last Session
                  </button>
                </div>
              </div>

              <div className="settings-divider" />

              <div className="settings-control-row">
                <div className="settings-control-row__info">
                  <label className="settings-control-row__label" htmlFor="settings-grace-input">
                    Undo Grace Timeout
                  </label>
                  <span className="settings-control-row__hint">
                    Keeps closed active processes alive briefly so <code>Ctrl+Shift+T</code> can
                    reattach them live (0–300s).
                  </span>
                </div>
                <div className="settings-number-wrap">
                  <input
                    id="settings-grace-input"
                    type="number"
                    min={0}
                    max={300}
                    step={1}
                    className="settings-number-input"
                    value={graceInput}
                    onChange={(e) => handleGraceChange(e.target.value)}
                    onBlur={handleGraceBlur}
                  />
                  <span className="settings-number-unit">seconds</span>
                </div>
              </div>

              <div className="settings-divider" />

              <div className="settings-control-row">
                <div className="settings-control-row__info">
                  <span className="settings-control-row__label">Smooth Inertial Scrolling</span>
                  <span className="settings-control-row__hint">
                    Adds silky momentum glide to wheel scrolling with a smart cursor-move brake
                    (passes straight through in <code>vim</code>, <code>htop</code>, and AI TUIs).
                  </span>
                </div>
                <div
                  className="settings-segmented"
                  role="radiogroup"
                  aria-label="Smooth Inertial Scrolling"
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={config.smooth_scrolling ?? true}
                    className={`settings-segmented__btn${
                      (config.smooth_scrolling ?? true) ? " settings-segmented__btn--active" : ""
                    }`}
                    onClick={() => applyConfigUpdate({ smooth_scrolling: true })}
                  >
                    On
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={!(config.smooth_scrolling ?? true)}
                    className={`settings-segmented__btn${
                      !(config.smooth_scrolling ?? true) ? " settings-segmented__btn--active" : ""
                    }`}
                    onClick={() => applyConfigUpdate({ smooth_scrolling: false })}
                  >
                    Off
                  </button>
                </div>
              </div>
            </div>

            <div className="settings-card">
              <div className="settings-control-row">
                <div className="settings-control-row__info">
                  <span className="settings-control-row__label">System Default Terminal</span>
                  <span className="settings-control-row__hint">
                    {defaultTermStatus
                      ? `${defaultTermStatus.summary} — ${defaultTermStatus.detail}`
                      : "Register Termon as your desktop environment's default terminal emulator."}
                  </span>
                  {defaultTermError && (
                    <span className="settings-error" role="alert">
                      {defaultTermError}
                    </span>
                  )}
                </div>
                <button
                  type="button"
                  className="btn btn--secondary"
                  disabled={settingDefaultTerm || Boolean(defaultTermStatus?.is_default)}
                  onClick={() => void handleSetDefaultTerminal()}
                >
                  {settingDefaultTerm
                    ? "Applying…"
                    : defaultTermStatus?.is_default
                      ? "Default Terminal ✓"
                      : "Set as Default Terminal"}
                </button>
              </div>
            </div>
          </section>
        )}

        {activeSection === "shortcuts" && (
          <section className="settings-section" aria-label="Keyboard Shortcuts">
            <header className="settings-section__header">
              <div>
                <h2 className="settings-section__title">Keyboard Shortcuts</h2>
                <p className="settings-section__desc">
                  Unified browser-style shortcuts for tabs, split panes, history, and clipboard.
                </p>
              </div>
            </header>

            {(() => {
              const isMac = resolvedPlatform === "macos";
              const mod = isMac ? "⌘" : "Ctrl";
              const groups: Array<{
                title: string;
                rows: Array<{ action: string; keys: string; note?: string }>;
              }> = [
                {
                  title: "Tabs & Windows",
                  rows: [
                    { action: "New Tab in current window", keys: `${mod}+T` },
                    {
                      action: "New Window (in current folder)",
                      keys: `${mod}+N`,
                      note: "Opens a new window starting in your active tab's folder",
                    },
                    { action: "Close Pane or Tab", keys: `${mod}+W` },
                    { action: "Reopen Closed Tab / Pane / Batch", keys: `${mod}+Shift+T` },
                    {
                      action: "New Anonymous (Incognito) Window",
                      keys: `${mod}+Shift+N`,
                      note: "Zero history saved",
                    },
                    ...(isMac
                      ? []
                      : [
                          {
                            action: "Launch New Termon Window (OS default)",
                            keys: "Ctrl+Alt+T",
                            note: "Works globally on desktop",
                          },
                        ]),
                    { action: "Switch to Tab 1 – 9", keys: `${mod}+1 .. ${mod}+9` },
                    { action: "Next / Previous Tab", keys: "Ctrl+Tab / Ctrl+Shift+Tab" },
                    {
                      action: "Reorder / Detach / Merge Tabs",
                      keys: "Drag tab",
                      note: "Drag out for new window, or onto another window's tab bar to merge",
                    },
                  ],
                },
                {
                  title: "Split Panes",
                  rows: [
                    { action: "Split Vertically (Left / Right)", keys: `${mod}+Shift+E` },
                    { action: "Split Horizontally (Top / Bottom)", keys: `${mod}+Shift+O` },
                    {
                      action: "Focus Adjacent Pane",
                      keys: isMac ? "⌘+Alt+Arrows" : "Alt+Arrows",
                    },
                    {
                      action: "Maximize / Restore Split Pane",
                      keys: `${mod}+Shift+X`,
                      note: "Expands the focused split pane to full width (requires 2+ splits)",
                    },
                  ],
                },
                {
                  title: "Text Zoom",
                  rows: [
                    { action: "Zoom Terminal Text In", keys: `${mod}++ / ${mod}+=` },
                    { action: "Zoom Terminal Text Out", keys: `${mod}+-` },
                    { action: "Reset Terminal Text Zoom", keys: `${mod}+0` },
                  ],
                },
                {
                  title: "History, Search & Settings",
                  rows: [
                    {
                      action: "Session History Explorer",
                      keys: isMac ? "⌘+H / ⌘+Y" : "Ctrl+H",
                    },
                    { action: "Toggle Command Log Sidebar", keys: `${mod}+Shift+L` },
                    { action: "Find in Active Pane", keys: `${mod}+Shift+F` },
                    { action: "Open Settings", keys: `${mod}+,` },
                  ],
                },
                {
                  title: "Clipboard & Word Editing",
                  rows: [
                    {
                      action: "Copy",
                      keys: isMac ? "⌘+C" : "Ctrl+C (with selection) / Ctrl+Shift+C",
                      note: isMac ? "Ctrl+C sends interrupt" : "Ctrl+C without selection interrupts",
                    },
                    {
                      action: "Paste",
                      keys: isMac ? "⌘+V" : "Ctrl+V / Ctrl+Shift+V",
                    },
                    {
                      action: "Delete / Jump Word",
                      keys: isMac
                        ? "Alt+Backspace / Delete / Arrows"
                        : "Ctrl+Backspace / Delete / Arrows",
                    },
                    {
                      action: "Pass Right-Click to TUI (vim/tmux)",
                      keys: "Shift+Right-Click",
                    },
                  ],
                },
              ];

              return groups.map((group) => (
                <div key={group.title} className="settings-card">
                  <div className="settings-card__header">
                    <h3 className="settings-card__title">{group.title}</h3>
                  </div>
                  <div className="settings-shortcut-list">
                    {group.rows.map((row) => (
                      <div key={row.action} className="settings-shortcut-row">
                        <div className="settings-shortcut-row__info">
                          <span className="settings-shortcut-row__action">{row.action}</span>
                          {row.note && (
                            <span className="settings-shortcut-row__note">{row.note}</span>
                          )}
                        </div>
                        <kbd className="settings-shortcut-kbd">{row.keys}</kbd>
                      </div>
                    ))}
                  </div>
                </div>
              ));
            })()}
          </section>
        )}

        {activeSection === "about" && (
          <section className="settings-section" aria-label="About Termon">
            <header className="settings-section__header">
              <div>
                <h2 className="settings-section__title">About Termon</h2>
                <p className="settings-section__desc">
                  Browser-style native desktop terminal built with Rust, Tauri v2, and WebGL —
                  100% free, offline, open-source, and ad-free.
                </p>
              </div>
              <span className="settings-about-version">v{TERMON_VERSION} • GPLv3</span>
            </header>

            <div className="settings-card">
              <div className="settings-card__header">
                <h3 className="settings-card__title">About the Tool</h3>
                <span className="settings-card__badge">Local-First &amp; Zero Telemetry</span>
              </div>
              <p className="settings-about-copy">
                Termon pairs a persistent native Rust daemon (<code>termond</code>) with a fast
                WebGL terminal UI so your workflow never gets lost. All session history, folder
                trails, and scrollback snapshots stay privately on your machine in SQLite WAL with
                FTS5 full-text search.
              </p>

              <div className="settings-about-grid">
                <div className="settings-about-feature">
                  <span className="settings-about-feature__title">Persistent PTY Daemon</span>
                  <span className="settings-about-feature__desc">
                    Live Undo Grace rescue keeps active processes running after accidental closes,
                    plus 30s scrollback checkpoints.
                  </span>
                </div>
                <div className="settings-about-feature">
                  <span className="settings-about-feature__title">Session &amp; Split Lineage</span>
                  <span className="settings-about-feature__desc">
                    Recursive splits, Ctrl+H history explorer, folder trails, and exact closed
                    split/tab restoration.
                  </span>
                </div>
                <div className="settings-about-feature">
                  <span className="settings-about-feature__title">Browser-Style Windows</span>
                  <span className="settings-about-feature__desc">
                    Drag tabs to reorder, detach into new windows, or merge live across windows
                    without restarting shells.
                  </span>
                </div>
                <div className="settings-about-feature">
                  <span className="settings-about-feature__title">
                    Smart Resume &amp; Anonymous Mode
                  </span>
                  <span className="settings-about-feature__desc">
                    Auto-resumes <code>agy</code> &amp; <code>claude</code> conversations, plus
                    zero-trace Anonymous windows (<code>Ctrl+Shift+N</code>).
                  </span>
                </div>
              </div>

              <div className="settings-about-actions">
                <button
                  type="button"
                  className="btn btn--secondary"
                  onClick={() => handleOpenUrl(TERMON_GITHUB_URL)}
                >
                  GitHub Repository ↗
                </button>
                <button
                  type="button"
                  className="btn btn--secondary"
                  onClick={() => handleOpenUrl(TERMON_RELEASES_URL)}
                >
                  Check Releases ↗
                </button>
                <button
                  type="button"
                  className="btn btn--secondary"
                  onClick={() => handleOpenUrl(TERMON_ISSUES_URL)}
                >
                  Report an Issue ↗
                </button>
              </div>
            </div>

            <div className="settings-card">
              <div className="settings-card__header">
                <h3 className="settings-card__title">Developer &amp; Ecosystem</h3>
                <button
                  type="button"
                  className="btn btn--secondary"
                  onClick={() => handleOpenUrl(DEVELOPER_GITHUB_URL)}
                >
                  @{DEVELOPER_HANDLE} ↗
                </button>
              </div>
              <p className="settings-about-copy">
                Designed and engineered by <strong>{DEVELOPER_HANDLE}</strong>. Explore other
                systems &amp; developer tools from the same author:
              </p>

              <div className="settings-about-projects">
                <div className="settings-about-project-row">
                  <div className="settings-about-project-row__info">
                    <span className="settings-about-project-row__name">BroCode Linux (BroCU)</span>
                    <span className="settings-about-project-row__desc">
                      Full Ubuntu 24.04 ARM64 developer environment, Vulkan GPU &amp; hardware
                      bridge on Android.
                    </span>
                  </div>
                  <button
                    type="button"
                    className="btn btn--secondary"
                    onClick={() => handleOpenUrl(BROCODE_GITHUB_URL)}
                  >
                    GitHub ↗
                  </button>
                </div>

                <div className="settings-about-project-row">
                  <div className="settings-about-project-row__info">
                    <span className="settings-about-project-row__name">TorGrid</span>
                    <span className="settings-about-project-row__desc">
                      Multi-circuit Tor routing &amp; round-robin load-balancing proxy and Android
                      VPN gateway.
                    </span>
                  </div>
                  <button
                    type="button"
                    className="btn btn--secondary"
                    onClick={() => handleOpenUrl(TORGRID_GITHUB_URL)}
                  >
                    GitHub ↗
                  </button>
                </div>
              </div>
            </div>

            <div className="settings-card">
              <div className="settings-card__header">
                <h3 className="settings-card__title">Support the Developer</h3>
                <button
                  type="button"
                  className="btn btn--primary"
                  onClick={() => handleOpenUrl(KOFI_SUPPORT_URL)}
                >
                  Buy a Coffee on Ko-fi ↗
                </button>
              </div>
              <p className="settings-about-copy">
                Termon is 100% free, open-source, and ad-free. If it improves your daily terminal
                workflow, you can support ongoing development via Ko-fi, Bitcoin (BTC), or Ethereum
                (ERC20):
              </p>

              <div className="settings-about-crypto">
                <div
                  className="settings-segmented"
                  role="tablist"
                  aria-label="Crypto donation network"
                >
                  <button
                    type="button"
                    role="tab"
                    aria-selected={selectedCrypto === "btc"}
                    className={`settings-segmented__btn${
                      selectedCrypto === "btc" ? " settings-segmented__btn--active" : ""
                    }`}
                    onClick={() => setSelectedCrypto("btc")}
                  >
                    Bitcoin (BTC)
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={selectedCrypto === "erc20"}
                    className={`settings-segmented__btn${
                      selectedCrypto === "erc20" ? " settings-segmented__btn--active" : ""
                    }`}
                    onClick={() => setSelectedCrypto("erc20")}
                  >
                    Ethereum (ERC20)
                  </button>
                </div>

                <div className="settings-about-wallet">
                  <WalletQrSvg
                    matrix={selectedCrypto === "btc" ? BTC_QR_MATRIX : ERC20_QR_MATRIX}
                    label={
                      selectedCrypto === "btc"
                        ? "Bitcoin donation QR code"
                        : "Ethereum ERC20 donation QR code"
                    }
                  />
                  <div className="settings-about-wallet__details">
                    <span className="settings-about-wallet__label">
                      {selectedCrypto === "btc"
                        ? "Bitcoin (BTC Network)"
                        : "ETH / USDT / USDC (Ethereum ERC20)"}
                    </span>
                    <code className="settings-about-wallet__address">
                      {selectedCrypto === "btc" ? BTC_SUPPORT_ADDRESS : ERC20_SUPPORT_ADDRESS}
                    </code>
                    <div className="settings-about-wallet__actions">
                      <button
                        type="button"
                        className="btn btn--secondary"
                        onClick={() => handleCopyWallet(selectedCrypto)}
                      >
                        {copiedWallet === selectedCrypto ? "Copied ✓" : "Copy Address"}
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            </div>

            <div className="settings-card">
              <div className="settings-card__header">
                <h3 className="settings-card__title">Open-Source Stack &amp; License</h3>
                <span className="settings-card__badge">GPLv3 / Commercial</span>
              </div>
              <p className="settings-about-copy">
                Dual-licensed under the <strong>GNU GPLv3</strong> (open-source — derivatives must
                stay open-source; closed-source clones prohibited) and a{" "}
                <strong>Commercial License</strong> for proprietary/white-label distribution
                (Copyright © 2026 {DEVELOPER_HANDLE}). Powered by Rust, Tauri v2, React 19,
                TypeScript, xterm.js + WebGL, portable-pty, SQLite (<code>rusqlite</code>), and
                Tokio.
              </p>
            </div>
          </section>
        )}
      </div>
    </div>
  );
}
