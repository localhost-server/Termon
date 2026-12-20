use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Keyboard shortcut preset for terminal interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeymapPreset {
    /// Browser-style tab and pane shortcuts (`Mod+T`, `Mod+W`, `Mod+Shift+T`, `Mod+H`).
    #[default]
    Browser,
    /// Traditional terminal mode where `Ctrl+<letter>` passes straight to the shell.
    ClassicTerminal,
}

/// Startup behavior on a cold launch after a clean shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupMode {
    /// Open a single fresh session tab.
    #[default]
    FreshTab,
    /// Automatically restore the most recently closed session batch.
    RestoreLastSession,
}

/// Maps a foreground command name to a suggested 1-click Smart Resume command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmartResumeRule {
    pub command: String,
    pub resume_command: String,
}

impl SmartResumeRule {
    /// Create a new Smart Resume rule.
    pub fn new(command: impl Into<String>, resume_command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            resume_command: resume_command.into(),
        }
    }
}

/// Visual theme and typography preferences persisted under `[theme]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    /// Active palette preset ID (e.g. `"termon"`, `"bro_default"`, `"dracula"`, `"tokyonight"`).
    pub preset: String,
    /// Terminal monospace font size in pixels (clamped to `10..=28` in UI).
    pub font_size: u16,
    /// UI chrome transparency percentage (`0..=100`, where `100` renders minimal borderless chrome).
    pub ui_transparency_pct: u8,
    /// Real OS desktop window opacity percentage (`40..=100`, where `100` is fully opaque).
    pub window_opacity_pct: u8,
    /// When `true`, UI chrome text color tracks `ui_border_hex` as a single unified accent.
    pub sync_text_to_border: bool,
    /// Custom UI chrome border/accent hex override (`None` uses the active preset's default).
    pub ui_border_hex: Option<String>,
    /// Custom UI chrome text hex override (`None` uses the active preset's default).
    pub ui_text_hex: Option<String>,
    /// Custom terminal background hex override (`None` uses the active preset's default).
    pub term_bg_hex: Option<String>,
    /// Custom terminal foreground text hex override (`None` uses the active preset's default).
    pub term_fg_hex: Option<String>,
    /// Custom terminal cursor/prompt highlight hex override (`None` uses the active preset's default).
    pub term_cursor_hex: Option<String>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            preset: "termon".to_string(),
            font_size: 14,
            ui_transparency_pct: 0,
            window_opacity_pct: 100,
            sync_text_to_border: false,
            ui_border_hex: None,
            ui_text_hex: None,
            term_bg_hex: None,
            term_fg_hex: None,
            term_cursor_hex: None,
        }
    }
}

/// Persistent user configuration loaded from `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub shell: String,
    pub keymap_preset: KeymapPreset,
    pub undo_grace_secs: u64,
    pub retention_days: u32,
    pub output_capture_cap_bytes: usize,
    pub startup_mode: StartupMode,
    pub alt_screen_passthrough: bool,
    pub shell_integration: bool,
    pub smooth_scrolling: bool,
    pub smart_resume_rules: Vec<SmartResumeRule>,
    pub custom_keybindings: BTreeMap<String, String>,
    pub theme: ThemeConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            shell: detect_default_shell(),
            keymap_preset: KeymapPreset::Browser,
            undo_grace_secs: 20,
            retention_days: 90,
            output_capture_cap_bytes: 65_536,
            startup_mode: StartupMode::FreshTab,
            alt_screen_passthrough: false,
            shell_integration: true,
            smooth_scrolling: true,
            smart_resume_rules: default_smart_resume_rules(),
            custom_keybindings: BTreeMap::new(),
            theme: ThemeConfig::default(),
        }
    }
}

/// Errors produced when reading or writing `config.toml`.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read or write config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse TOML config: {0}")]
    TomlDecode(#[from] toml::de::Error),
    #[error("failed to serialize TOML config: {0}")]
    TomlEncode(#[from] toml::ser::Error),
}

/// Return the OS-standard path to Termon's `config.toml`.
pub fn default_config_path() -> PathBuf {
    let base = dirs::config_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("termon").join("config.toml")
}

/// Load configuration from `path`, returning `Config::default()` if the file does not exist.
pub fn load_config(path: &Path) -> Result<Config, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok(toml::from_str(&raw)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(err) => Err(ConfigError::Io(err)),
    }
}

/// Persist `config` as pretty-printed TOML at `path`, creating parent directories if needed.
pub fn save_config(path: &Path, config: &Config) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let encoded = toml::to_string_pretty(config)?;
    std::fs::write(path, encoded)?;
    Ok(())
}

fn default_smart_resume_rules() -> Vec<SmartResumeRule> {
    vec![
        SmartResumeRule::new("claude", "claude --continue"),
        SmartResumeRule::new("agy", "agy"),
        SmartResumeRule::new("codex", "codex resume --last"),
        SmartResumeRule::new("gemini", "gemini --resume"),
        SmartResumeRule::new("opencode", "opencode --continue"),
        SmartResumeRule::new("aider", "aider --restore-chat-history"),
        SmartResumeRule::new("kiro-cli", "kiro-cli chat --resume"),
    ]
}

fn detect_default_shell() -> String {
    if let Ok(shell) = std::env::var("SHELL") {
        let trimmed = shell.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    #[cfg(windows)]
    {
        if let Ok(comspec) = std::env::var("COMSPEC") {
            let trimmed = comspec.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        "powershell.exe".to_string()
    }

    #[cfg(not(windows))]
    {
        "/bin/bash".to_string()
    }
}
