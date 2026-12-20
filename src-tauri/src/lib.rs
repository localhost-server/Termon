use base64::Engine as _;
use interprocess::local_socket::{
    tokio::{prelude::*, Listener, Stream},
    ListenerOptions, Name,
};
#[cfg(unix)]
use interprocess::local_socket::{GenericFilePath, ToFsName};
#[cfg(windows)]
use interprocess::local_socket::{GenericNamespaced, ToNsName};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use termon_core::config::{default_config_path, save_config, Config};
use termon_core::protocol::{
    default_ipc_endpoint_name, encode_client_message, encode_frame, try_decode_frame,
    ClientMessage, ClientRequest, DaemonEvent, DaemonMessage, DaemonResponse, Frame,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

/// Tauri event emitted with base64-encoded raw PTY stdout chunks.
pub const EVENT_PTY_DATA: &str = "termon://pty-data";
/// Tauri event emitted for asynchronous [`DaemonEvent`] broadcasts from `termond`.
pub const EVENT_DAEMON_EVENT: &str = "termon://daemon-event";
/// Tauri event emitted to a specific window when focusing an already-open session tab.
pub const EVENT_FOCUS_SESSION: &str = "termon://focus-session";
/// Tauri event emitted to an existing window when an external launch should open as a new tab.
pub const EVENT_OPEN_NEW_TAB: &str = "termon://open-new-tab";
/// Tauri event emitted to a target window to adopt live session(s) moved/merged from another window.
pub const EVENT_ADOPT_SESSIONS: &str = "termon://adopt-sessions";
/// Tauri event emitted to a source window to detach session(s) moved/merged to another window.
pub const EVENT_DETACH_SESSIONS: &str = "termon://detach-sessions";
/// Tauri event emitted to a target window to highlight its tab bar during cross-window tab drag.
pub const EVENT_TAB_DROP_PREVIEW: &str = "termon://tab-drop-preview";
/// Tauri event emitted to a window when the user drops OS file(s) (e.g. images) onto it.
pub const EVENT_FILES_DROPPED: &str = "termon://files-dropped";

const OUTBOX_CAPACITY: usize = 1024;
const PTY_COALESCE_WINDOW: Duration = Duration::from_millis(8);
const PTY_COALESCE_MAX_BYTES: usize = 64 * 1024;
const DAEMON_SPAWN_TIMEOUT: Duration = Duration::from_secs(3);
const RPC_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const SINGLE_INSTANCE_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_WINDOW_WIDTH: f64 = 1200.0;
const DEFAULT_WINDOW_HEIGHT: f64 = 780.0;
const MIN_WINDOW_WIDTH: f64 = 240.0;
const MIN_WINDOW_HEIGHT: f64 = 140.0;

/// Window identity and incognito flag returned by `get_window_mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowMode {
    pub label: String,
    pub incognito: bool,
}

/// Summary metadata for an open Termon desktop window returned by `list_windows`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub label: String,
    pub title: String,
    pub incognito: bool,
    pub session_count: usize,
    pub is_current: bool,
    pub is_focused: bool,
}

/// Payload emitted on [`EVENT_PTY_DATA`] (`termon://pty-data`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyDataEvent {
    pub pane_id: String,
    pub data_b64: String,
}

/// Payload emitted on [`EVENT_FOCUS_SESSION`] (`termon://focus-session`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusSessionEvent {
    pub target_window: String,
    pub session_id: String,
}

/// Payload emitted on [`EVENT_OPEN_NEW_TAB`] (`termon://open-new-tab`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenNewTabEvent {
    pub target_window: String,
    pub cwd: Option<String>,
    pub command: Option<String>,
}

/// Payload emitted on [`EVENT_ADOPT_SESSIONS`] (`termon://adopt-sessions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptSessionsEvent {
    pub target_window: String,
    pub session_ids: Vec<String>,
    pub activate_session_id: Option<String>,
}

/// Payload emitted on [`EVENT_DETACH_SESSIONS`] (`termon://detach-sessions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachSessionsEvent {
    pub target_window: String,
    pub session_ids: Vec<String>,
    pub close_if_empty: bool,
    pub force_close_window: bool,
}

/// Payload emitted on [`EVENT_TAB_DROP_PREVIEW`] (`termon://tab-drop-preview`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabDropPreviewEvent {
    pub target_window: String,
    pub active: bool,
    pub tab_title: Option<String>,
}

/// Payload emitted on [`EVENT_FILES_DROPPED`] (`termon://files-dropped`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesDroppedEvent {
    pub target_window: String,
    pub paths: Vec<String>,
}

/// Resolve the desktop display name (`Termon` by default, or `TERMON_APP_NAME` e.g. `DTermon` for
/// isolated side-by-side debug profiles).
pub fn resolve_app_display_name() -> String {
    std::env::var("TERMON_APP_NAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Termon".to_string())
}

/// Target window returned by `update_tab_drag_hover` when dragging a tab over another Termon window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabDropHoverTarget {
    pub label: String,
    pub title: String,
}

/// Result returned by `complete_cross_window_tab_drag`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossWindowDropResult {
    pub action: String,
    pub target_label: Option<String>,
}

/// Physical screen geometry of a window used for cross-window tab drop hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowDropRect {
    pub outer_x: f64,
    pub outer_y: f64,
    pub outer_width: f64,
    pub outer_height: f64,
    pub inner_y: f64,
    pub scale_factor: f64,
}

/// Return `true` if physical screen coordinates `(cursor_x, cursor_y)` fall inside a window's
/// generous titlebar + tab bar drop zone.
pub fn point_in_window_tab_drop_zone(cursor_x: f64, cursor_y: f64, rect: &WindowDropRect) -> bool {
    if rect.outer_width <= 0.0 || rect.outer_height <= 0.0 {
        return false;
    }
    let scale = rect.scale_factor.max(0.5);
    let min_x = rect.outer_x;
    let max_x = rect.outer_x + rect.outer_width;
    let min_y = rect.outer_y - (12.0 * scale);
    let tab_band_bottom = rect.inner_y + (110.0 * scale);
    let max_y = tab_band_bottom.min(rect.outer_y + rect.outer_height);
    cursor_x >= min_x && cursor_x <= max_x && cursor_y >= min_y && cursor_y <= max_y
}

/// CLI launch options passed when invoked as an OS default terminal (`--working-directory`, `-e`, `--run-file`, `--incognito`, `--new-window`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchOptions {
    pub cwd: Option<String>,
    pub command: Option<String>,
    pub incognito: bool,
    #[serde(default)]
    pub new_window: bool,
    #[serde(default)]
    pub explicit_launch: bool,
    #[serde(default)]
    pub adopt_session_ids: Vec<String>,
    #[serde(skip)]
    pub set_default_and_exit: bool,
}

/// Status of Termon's registration as the OS default terminal emulator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultTerminalStatus {
    pub is_default: bool,
    pub summary: String,
    pub detail: String,
}

fn contains_unsafe_control_chars(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\r' | '\n' | '\0') || c.is_control())
}

fn quote_posix_arg(arg: &str) -> String {
    let clean: String = arg
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
        .collect();
    if !clean.is_empty()
        && clean.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '.' | '/' | ':' | '@' | '%' | '+' | '=' | ',' | '-')
        })
    {
        return clean;
    }
    let mut out = String::with_capacity(clean.len() + 2);
    out.push('\'');
    for ch in clean.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Validate and build a shell command to execute a script or binary selected from a file manager ("Run in Termon").
///
/// Rejects paths containing control characters (`\r`, `\n`, `\0`, etc.) so a crafted filename
/// cannot break out of a single-line shell invocation.
pub fn try_build_run_file_command(path: &Path) -> Result<String, String> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("run-file path must not be empty".to_string());
    }
    if contains_unsafe_control_chars(&raw) {
        return Err("run-file path contains unsafe control characters".to_string());
    }
    Ok(build_run_file_command(path))
}

/// Build a shell command to execute a script or binary selected from a file manager ("Run in Termon").
pub fn build_run_file_command(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let quoted = quote_posix_arg(&raw);

    #[cfg(unix)]
    let is_executable = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    };
    #[cfg(not(unix))]
    let is_executable = false;

    if is_executable {
        return quoted;
    }

    match path
        .extension()
        .and_then(OsStr::to_str)
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("py" | "pyw") => format!("python3 {quoted}"),
        Some("sh" | "bash") => format!("bash {quoted}"),
        Some("fish") => format!("fish {quoted}"),
        Some("zsh") => format!("zsh {quoted}"),
        Some("js" | "mjs" | "cjs") => format!("node {quoted}"),
        Some("rb") => format!("ruby {quoted}"),
        Some("pl") => format!("perl {quoted}"),
        _ => quoted,
    }
}

/// Parse standard Linux/desktop default-terminal CLI flags:
/// `--working-directory <dir>`, `--cwd <dir>`, `-d <dir>`, `--run-file <file>`,
/// `-e <cmd> [args...]`, `-- <cmd> [args...]`, `--incognito` / `--anonymous`, and `--set-default`.
pub fn parse_launch_options(args: &[String]) -> LaunchOptions {
    let mut opts = LaunchOptions::default();
    let mut i = 1usize; // skip argv[0]
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--incognito" || arg == "--anonymous" {
            opts.incognito = true;
            i += 1;
        } else if arg == "--new-window" || arg == "-w" {
            opts.new_window = true;
            i += 1;
        } else if arg == "--set-default" {
            opts.set_default_and_exit = true;
            i += 1;
        } else if arg == "--working-directory"
            || arg == "--cwd"
            || arg == "-d"
            || arg == "--workdir"
        {
            if let Some(dir) = args.get(i + 1) {
                if !dir.trim().is_empty() {
                    opts.cwd = Some(dir.clone());
                    opts.explicit_launch = true;
                }
                i += 2;
            } else {
                i += 1;
            }
        } else if let Some(dir) = arg
            .strip_prefix("--working-directory=")
            .or_else(|| arg.strip_prefix("--cwd="))
            .or_else(|| arg.strip_prefix("--workdir="))
        {
            if !dir.trim().is_empty() {
                opts.cwd = Some(dir.to_string());
                opts.explicit_launch = true;
            }
            i += 1;
        } else if arg == "--run-file" {
            if let Some(file_arg) = args.get(i + 1) {
                let trimmed = file_arg.trim();
                if !trimmed.is_empty() && !contains_unsafe_control_chars(file_arg) {
                    let path = Path::new(trimmed);
                    if let Ok(cmd) = try_build_run_file_command(path) {
                        if opts.cwd.is_none() {
                            if let Some(parent) = path.parent() {
                                if !parent.as_os_str().is_empty() {
                                    opts.cwd = Some(parent.to_string_lossy().to_string());
                                }
                            }
                        }
                        opts.command = Some(cmd);
                        opts.explicit_launch = true;
                    }
                } else if !trimmed.is_empty() {
                    tracing::warn!("refusing --run-file path containing control characters");
                }
                i += 2;
            } else {
                i += 1;
            }
        } else if arg == "-e" || arg == "-x" || arg == "--" {
            let rest = &args[i + 1..];
            if rest
                .iter()
                .any(|a| a.chars().any(|c| matches!(c, '\r' | '\n' | '\0')))
            {
                tracing::warn!("refusing -e command containing newline or NUL control characters");
                break;
            }
            if rest.len() == 1 {
                let single = rest[0].trim();
                if !single.is_empty() {
                    let cmd = if single.contains(' ') && Path::new(single).is_file() {
                        quote_posix_arg(single)
                    } else {
                        single.to_string()
                    };
                    opts.command = Some(cmd);
                    opts.explicit_launch = true;
                }
            } else if rest.len() > 1 {
                let joined = rest
                    .iter()
                    .map(|a| quote_posix_arg(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                opts.command = Some(joined);
                opts.explicit_launch = true;
            }
            break;
        } else {
            i += 1;
        }
    }
    opts
}

/// Resolve the best icon value for KDE/Dolphin `.desktop` entries.
/// Using an absolute PNG path when installed bypasses stale in-memory Qt/KDE
/// icon theme caches in already-running Dolphin windows.
fn resolve_dolphin_termon_icon() -> String {
    for candidate in [
        "/usr/share/icons/hicolor/64x64/apps/termon.png",
        "/usr/share/pixmaps/termon.png",
    ] {
        if Path::new(candidate).is_file() {
            return candidate.to_string();
        }
    }
    if let Some(data_dir) = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    {
        let user_icon = data_dir.join("icons/hicolor/64x64/apps/termon.png");
        if user_icon.is_file() {
            return user_icon.to_string_lossy().into_owned();
        }
    }
    "termon".to_string()
}

/// Generate the KDE/Dolphin right-click service menu entry for "Open in Termon".
pub fn render_dolphin_open_here_desktop(termon_exec: &str) -> String {
    let exec_cmd = quote_posix_arg(termon_exec);
    let icon = resolve_dolphin_termon_icon();
    format!(
        "[Desktop Entry]\n\
         Type=Service\n\
         TryExec={termon_exec}\n\
         MimeType=inode/directory;application/x-directory;\n\
         X-KDE-Protocols=file\n\
         Actions=openInTermon;\n\
         X-KDE-ServiceTypes=KonqPopupMenu/Plugin\n\
         X-KDE-Priority=TopLevel\n\
         \n\
         [Desktop Action openInTermon]\n\
         Name=Open in Termon\n\
         Icon={icon}\n\
         Exec={exec_cmd} --working-directory %f\n"
    )
}

/// Generate the KDE/Dolphin right-click service menu entry for "Run in Termon".
pub fn render_dolphin_run_in_desktop(termon_exec: &str) -> String {
    let exec_cmd = quote_posix_arg(termon_exec);
    let icon = resolve_dolphin_termon_icon();
    format!(
        "[Desktop Entry]\n\
         Type=Service\n\
         TryExec={termon_exec}\n\
         MimeType=application/x-executable;application/x-shellscript;text/x-shellscript;application/x-sh;text/x-python;text/x-python3;application/x-python-code;\n\
         X-KDE-Protocols=file\n\
         Actions=runInTermon;\n\
         X-KDE-ServiceTypes=KonqPopupMenu/Plugin\n\
         X-KDE-Priority=TopLevel\n\
         \n\
         [Desktop Action runInTermon]\n\
         Name=Run in Termon\n\
         Icon={icon}\n\
         Exec={exec_cmd} --run-file %f\n"
    )
}

/// Generate GNOME Nautilus script for "Open in Termon".
pub fn render_nautilus_open_here_script(termon_exec: &str) -> String {
    let exec_cmd = quote_posix_arg(termon_exec);
    format!(
        "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         target=\"\"\n\
         if [ -n \"${{NAUTILUS_SCRIPT_SELECTED_FILE_PATHS:-}}\" ]; then\n\
           first_line=\"$(printf '%s\\n' \"$NAUTILUS_SCRIPT_SELECTED_FILE_PATHS\" | head -n 1)\"\n\
           if [ -d \"$first_line\" ]; then\n\
             target=\"$first_line\"\n\
           elif [ -e \"$first_line\" ]; then\n\
             target=\"$(dirname \"$first_line\")\"\n\
           fi\n\
         fi\n\
         if [ -z \"$target\" ] && [ -n \"${{NAUTILUS_SCRIPT_CURRENT_URI:-}}\" ]; then\n\
           uri=\"${{NAUTILUS_SCRIPT_CURRENT_URI#file://}}\"\n\
           target=\"$(python3 -c 'import sys, urllib.parse; print(urllib.parse.unquote(sys.argv[1]))' \"$uri\" 2>/dev/null || printf '%s' \"$uri\")\"\n\
         fi\n\
         if [ -z \"$target\" ]; then\n\
           target=\"${{PWD:-$HOME}}\"\n\
         fi\n\
         exec {exec_cmd} --working-directory \"$target\"\n"
    )
}

/// Generate GNOME Nautilus script for "Run in Termon".
pub fn render_nautilus_run_in_script(termon_exec: &str) -> String {
    let exec_cmd = quote_posix_arg(termon_exec);
    format!(
        "#!/usr/bin/env bash\n\
         set -euo pipefail\n\
         first_line=\"$(printf '%s\\n' \"${{NAUTILUS_SCRIPT_SELECTED_FILE_PATHS:-}}\" | head -n 1)\"\n\
         if [ -n \"$first_line\" ] && [ -f \"$first_line\" ]; then\n\
           exec {exec_cmd} --run-file \"$first_line\"\n\
         fi\n\
         exec {exec_cmd} --working-directory \"${{PWD:-$HOME}}\"\n"
    )
}

/// Prepend `desktop_id` at the top of an `xdg-terminals.list` file without duplicates.
pub fn upsert_xdg_terminals_list(existing: &str, desktop_id: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(desktop_id.to_string());
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed == desktop_id {
            continue;
        }
        lines.push(line.to_string());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Set or replace `TerminalEmulator=<name>` in an XFCE `helpers.rc` file.
pub fn upsert_xfce_helpers_rc(existing: &str, terminal_name: &str) -> String {
    let mut replaced = false;
    let mut out: Vec<String> = Vec::new();
    for line in existing.lines() {
        if line.trim_start().starts_with("TerminalEmulator=") {
            if !replaced {
                out.push(format!("TerminalEmulator={terminal_name}"));
                replaced = true;
            }
        } else {
            out.push(line.to_string());
        }
    }
    if !replaced {
        out.push(format!("TerminalEmulator={terminal_name}"));
    }
    let mut joined = out.join("\n");
    joined.push('\n');
    joined
}

#[cfg(target_os = "linux")]
fn find_in_path_bin(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn linux_xdg_config_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
}

#[cfg(target_os = "linux")]
fn linux_xdg_data_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
}

#[cfg(target_os = "linux")]
fn find_system_gsettings() -> Option<PathBuf> {
    let system_bin = Path::new("/usr/bin/gsettings");
    if system_bin.is_file() {
        return Some(system_bin.to_path_buf());
    }
    find_in_path_bin("gsettings")
}

#[cfg(target_os = "linux")]
fn find_kwriteconfig() -> Option<PathBuf> {
    for name in ["kwriteconfig6", "kwriteconfig5"] {
        let sys = Path::new("/usr/bin").join(name);
        if sys.is_file() {
            return Some(sys);
        }
        if let Some(found) = find_in_path_bin(name) {
            return Some(found);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn write_executable_file(path: &Path, content: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create `{}`: {err}", parent.display()))?;
    }
    std::fs::write(path, content)
        .map_err(|err| format!("failed to write `{}`: {err}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|err| format!("failed to chmod `{}`: {err}", path.display()))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_linux_file_manager_menus(termon_exec: &str) -> Vec<String> {
    let mut installed = Vec::new();
    let Some(data_dir) = linux_xdg_data_dir() else {
        return installed;
    };

    // Ensure a user-level hicolor icon exists for tarball/dev installs without /usr/share icons.
    if !Path::new("/usr/share/icons/hicolor/64x64/apps/termon.png").is_file()
        && !Path::new("/usr/share/pixmaps/termon.png").is_file()
    {
        let user_icon = data_dir
            .join("icons")
            .join("hicolor")
            .join("64x64")
            .join("apps")
            .join("termon.png");
        if let Some(parent) = user_icon.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&user_icon, include_bytes!("../icons/64x64.png"));
    }

    // Dolphin / KDE 6 (`kio/servicemenus`) and KDE 5 (`kservices5/ServiceMenus`)
    let open_here = render_dolphin_open_here_desktop(termon_exec);
    let run_in = render_dolphin_run_in_desktop(termon_exec);
    let kde_dirs = [
        data_dir.join("kio").join("servicemenus"),
        data_dir.join("kservices5").join("ServiceMenus"),
    ];
    let mut kde_ok = false;
    for dir in &kde_dirs {
        let r1 = write_executable_file(&dir.join("termon-open-here.desktop"), &open_here);
        let r2 = write_executable_file(&dir.join("termon-run-in.desktop"), &run_in);
        if r1.is_ok() && r2.is_ok() {
            kde_ok = true;
        }
    }
    if kde_ok {
        installed.push("Dolphin Menus".to_string());
        for sycoca in ["kbuildsycoca6", "kbuildsycoca5"] {
            if let Some(bin) = find_in_path_bin(sycoca) {
                let _ = std::process::Command::new(bin)
                    .arg("--noincremental")
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    // GNOME Nautilus scripts (`~/.local/share/nautilus/scripts/`)
    let nautilus_scripts = data_dir.join("nautilus").join("scripts");
    if nautilus_scripts.is_dir() || Path::new("/usr/bin/nautilus").is_file() {
        let open_script = render_nautilus_open_here_script(termon_exec);
        let run_script = render_nautilus_run_in_script(termon_exec);
        if write_executable_file(&nautilus_scripts.join("Open in Termon"), &open_script).is_ok()
            && write_executable_file(&nautilus_scripts.join("Run in Termon"), &run_script).is_ok()
        {
            installed.push("Nautilus Scripts".to_string());
        }
    }

    installed
}

#[cfg(target_os = "linux")]
fn ensure_user_desktop_entry(termon_exec: &str) -> Result<(), String> {
    if Path::new("/usr/share/applications/termon.desktop").is_file() {
        return Ok(());
    }
    let Some(data_dir) = linux_xdg_data_dir() else {
        return Ok(());
    };
    let apps_dir = data_dir.join("applications");
    std::fs::create_dir_all(&apps_dir)
        .map_err(|err| format!("failed to create `{}`: {err}", apps_dir.display()))?;
    let desktop_path = apps_dir.join("termon.desktop");
    let icon = resolve_dolphin_termon_icon();
    let contents = format!(
        "[Desktop Entry]\n\
         Name=Termon\n\
         Comment=Fast browser-style terminal with session history, split lineage, and restore\n\
         TryExec={termon_exec}\n\
         Exec={termon_exec}\n\
         Icon={icon}\n\
         Terminal=false\n\
         Type=Application\n\
         Categories=System;TerminalEmulator;\n\
         StartupWMClass=termon\n\
         X-ExecArg=-e\n"
    );
    std::fs::write(&desktop_path, contents)
        .map_err(|err| format!("failed to write `{}`: {err}", desktop_path.display()))?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn query_default_terminal_status() -> DefaultTerminalStatus {
    let mut active_handlers: Vec<String> = Vec::new();

    // Check GNOME gsettings
    if let Some(gsettings) = find_system_gsettings() {
        if let Ok(output) = std::process::Command::new(&gsettings)
            .args([
                "get",
                "org.gnome.desktop.default-applications.terminal",
                "exec",
            ])
            .output()
        {
            if output.status.success() {
                let val = String::from_utf8_lossy(&output.stdout);
                if val.contains("termon") {
                    active_handlers.push("GNOME".to_string());
                }
            }
        }
    }

    // Check XDG xdg-terminals.list
    if let Some(cfg_dir) = linux_xdg_config_dir() {
        let xdg_list = cfg_dir.join("xdg-terminals.list");
        if let Ok(text) = std::fs::read_to_string(xdg_list) {
            if let Some(first) = text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))
            {
                if first == "termon.desktop" {
                    active_handlers.push("XDG".to_string());
                }
            }
        }

        // Check KDE kdeglobals
        let kdeglobals = cfg_dir.join("kdeglobals");
        if let Ok(text) = std::fs::read_to_string(kdeglobals) {
            if text.contains("TerminalApplication=termon")
                || text.contains("TerminalService=termon.desktop")
            {
                active_handlers.push("KDE".to_string());
            }
        }
    }

    // Check Debian/Ubuntu x-terminal-emulator symlink
    if let Ok(target) = std::fs::canonicalize("/etc/alternatives/x-terminal-emulator") {
        if target
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name == "termon")
        {
            active_handlers.push("x-terminal-emulator".to_string());
        }
    }

    if active_handlers.is_empty() {
        DefaultTerminalStatus {
            is_default: false,
            summary: "Not set as default terminal".to_string(),
            detail: "Click to set Termon as your default terminal for GNOME, KDE/Dolphin, XFCE, and XDG.".to_string(),
        }
    } else {
        DefaultTerminalStatus {
            is_default: true,
            summary: format!("Default terminal ({})", active_handlers.join(", ")),
            detail: "Termon is configured as your desktop default terminal.".to_string(),
        }
    }
}

#[cfg(target_os = "linux")]
pub fn apply_set_as_default_terminal() -> Result<DefaultTerminalStatus, String> {
    let termon_exec = if Path::new("/usr/bin/termon").is_file() {
        "termon".to_string()
    } else if let Ok(exe) = std::env::current_exe() {
        exe.to_string_lossy().to_string()
    } else {
        "termon".to_string()
    };

    ensure_user_desktop_entry(&termon_exec)?;

    let mut configured: Vec<String> = Vec::new();

    // 1. GNOME (Ubuntu / Fedora Workstation)
    if let Some(gsettings) = find_system_gsettings() {
        let set_exec = std::process::Command::new(&gsettings)
            .args([
                "set",
                "org.gnome.desktop.default-applications.terminal",
                "exec",
                &termon_exec,
            ])
            .status();
        let set_arg = std::process::Command::new(&gsettings)
            .args([
                "set",
                "org.gnome.desktop.default-applications.terminal",
                "exec-arg",
                "-e",
            ])
            .status();
        if set_exec.is_ok_and(|s| s.success()) && set_arg.is_ok_and(|s| s.success()) {
            configured.push("GNOME".to_string());
        }
    }

    // 2. KDE Plasma / Konsole / Dolphin
    if let Some(kwrite) = find_kwriteconfig() {
        let s1 = std::process::Command::new(&kwrite)
            .args([
                "--file",
                "kdeglobals",
                "--group",
                "General",
                "--key",
                "TerminalApplication",
                &termon_exec,
            ])
            .status();
        let s2 = std::process::Command::new(&kwrite)
            .args([
                "--file",
                "kdeglobals",
                "--group",
                "General",
                "--key",
                "TerminalService",
                "termon.desktop",
            ])
            .status();
        if s1.is_ok_and(|s| s.success()) && s2.is_ok_and(|s| s.success()) {
            configured.push("KDE".to_string());
        }
    }

    // 3. XDG xdg-terminals.list (Freedesktop default terminal standard)
    if let Some(cfg_dir) = linux_xdg_config_dir() {
        let _ = std::fs::create_dir_all(&cfg_dir);
        let xdg_list = cfg_dir.join("xdg-terminals.list");
        let existing = std::fs::read_to_string(&xdg_list).unwrap_or_default();
        let updated = upsert_xdg_terminals_list(&existing, "termon.desktop");
        if std::fs::write(&xdg_list, updated).is_ok() {
            configured.push("XDG".to_string());
        }

        // 4. XFCE helpers.rc (only when XFCE config dir exists)
        let xfce_dir = cfg_dir.join("xfce4");
        if xfce_dir.is_dir() {
            let helpers = xfce_dir.join("helpers.rc");
            let existing_rc = std::fs::read_to_string(&helpers).unwrap_or_default();
            if std::fs::write(&helpers, upsert_xfce_helpers_rc(&existing_rc, "termon")).is_ok() {
                configured.push("XFCE".to_string());
            }
        }
    }

    // 5. File manager right-click menus ("Open in Termon" & "Run in Termon")
    configured.extend(install_linux_file_manager_menus(&termon_exec));

    if configured.is_empty() {
        return Err("could not update any Linux desktop default-terminal setting".to_string());
    }

    let mut status = query_default_terminal_status();
    status.is_default = true;
    status.summary = format!("Default terminal ({})", configured.join(", "));
    status.detail =
        "Configured Termon as default terminal and added right-click Open/Run in Termon file manager menus."
            .to_string();
    Ok(status)
}

#[cfg(target_os = "windows")]
pub fn query_default_terminal_status() -> DefaultTerminalStatus {
    DefaultTerminalStatus {
        is_default: false,
        summary: "Configure in Windows Settings".to_string(),
        detail: "Windows 11 manages the Default Terminal Application in Settings → System → For Developers."
            .to_string(),
    }
}

#[cfg(target_os = "windows")]
pub fn apply_set_as_default_terminal() -> Result<DefaultTerminalStatus, String> {
    open::that_detached("ms-settings:developers")
        .map_err(|err| format!("failed to open Windows Developer Settings: {err}"))?;
    Ok(DefaultTerminalStatus {
        is_default: false,
        summary: "Opened Windows Settings".to_string(),
        detail: "Select Termon under Default Terminal Application in the opened Settings window."
            .to_string(),
    })
}

#[cfg(target_os = "macos")]
pub fn query_default_terminal_status() -> DefaultTerminalStatus {
    DefaultTerminalStatus {
        is_default: false,
        summary: "Configure in macOS Finder / Open With".to_string(),
        detail: "On macOS, set Termon as the default handler for .command / shell files via Finder → Get Info → Open With."
            .to_string(),
    }
}

#[cfg(target_os = "macos")]
pub fn apply_set_as_default_terminal() -> Result<DefaultTerminalStatus, String> {
    Ok(DefaultTerminalStatus {
        is_default: false,
        summary: "macOS manual step required".to_string(),
        detail: "In Finder, select a .command file → Get Info → Open With → Termon → Change All."
            .to_string(),
    })
}

/// Event forwarded out of the multiplexed [`DaemonConnection`] reader loop.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeEvent {
    PtyData(PtyDataEvent),
    DaemonEvent(Box<DaemonEvent>),
}

type EventSink = Arc<dyn Fn(BridgeEvent) + Send + Sync>;

/// Parse whether a window is incognito from its URL or query string (e.g. `?incognito=1`).
pub fn parse_window_mode_from_query(label: impl Into<String>, query_or_url: &str) -> WindowMode {
    let without_fragment = query_or_url.split('#').next().unwrap_or("");
    let query = match without_fragment.split_once('?') {
        Some((_, q)) => q,
        None => without_fragment,
    };

    let incognito = query
        .split('&')
        .filter(|part| !part.is_empty())
        .any(|pair| {
            let Some((key, value)) = pair.split_once('=') else {
                return false;
            };
            key.eq_ignore_ascii_case("incognito")
                && (value == "1"
                    || value.eq_ignore_ascii_case("true")
                    || value.eq_ignore_ascii_case("yes"))
        });

    WindowMode {
        label: label.into(),
        incognito,
    }
}

/// Platform-specific executable name for the `termond` background daemon.
pub fn termond_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "termond.exe"
    }
    #[cfg(not(windows))]
    {
        "termond"
    }
}

/// Locate the `termond` binary next to `current_exe` first, then in `PATH`.
pub fn resolve_termond_binary_path(
    current_exe: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    let bin_name = termond_binary_name();

    if let Some(exe_dir) = current_exe.and_then(Path::parent) {
        let sibling = exe_dir.join(bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }

        // During `cargo test`, test binaries live under `target/<profile>/deps/`,
        // while `termond` is built into `target/<profile>/`.
        if exe_dir.file_name() == Some(OsStr::new("deps")) {
            if let Some(parent_dir) = exe_dir.parent() {
                let candidate = parent_dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Discover the `termond` executable path from the running environment.
pub fn discover_termond_binary() -> PathBuf {
    let current_exe = std::env::current_exe().ok();
    let path_env = std::env::var_os("PATH");
    resolve_termond_binary_path(current_exe.as_deref(), path_env.as_deref())
        .unwrap_or_else(|| PathBuf::from(termond_binary_name()))
}

/// Resolve the local IPC endpoint, honoring `TERMON_IPC_ENDPOINT` when set.
pub fn resolve_ipc_endpoint() -> String {
    std::env::var("TERMON_IPC_ENDPOINT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_ipc_endpoint_name)
}

/// Resolve the local IPC endpoint used by the primary Termon UI instance to accept external launches.
pub fn resolve_ui_ipc_endpoint() -> String {
    if let Ok(explicit) = std::env::var("TERMON_UI_IPC_ENDPOINT") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let daemon_ep = resolve_ipc_endpoint();
    #[cfg(unix)]
    {
        if let Some(stem) = daemon_ep.strip_suffix(".sock") {
            return format!("{stem}-ui.sock");
        }
        format!("{daemon_ep}-ui.sock")
    }
    #[cfg(windows)]
    {
        format!("{daemon_ep}-ui")
    }
}

/// Return the current user's home directory from standard environment variables.
pub fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn paths_refer_to_same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Decide whether an external `termon` launch (while an instance is already running) should open
/// an independent new window or attach as a new tab inside an existing window.
///
/// - `--new-window` or `--incognito`: always opens an independent window.
/// - `-e` / `--run-file` (has command): attaches as a new tab in the existing window.
/// - Launched in the user's home directory (e.g. `Ctrl+Alt+T` or app launcher): opens an
///   independent new window.
/// - Launched in a specific non-home directory (e.g. "Open in Termon" in a project folder):
///   attaches as a new tab in the existing window.
pub fn should_open_new_window_on_external_launch(
    launch: &LaunchOptions,
    home_dir: Option<&Path>,
) -> bool {
    if launch.new_window || launch.incognito {
        return true;
    }
    if launch.command.is_some() {
        return false;
    }
    match (launch.cwd.as_deref(), home_dir) {
        (None, _) => true,
        (Some(cwd), Some(home)) => paths_refer_to_same_dir(Path::new(cwd), home),
        (Some(_), None) => false,
    }
}

/// Format a human-readable display title for a Termon window in the tab-transfer menu.
pub fn format_window_display_title(
    window_number: usize,
    tab_titles: &[String],
    incognito: bool,
) -> String {
    let prefix = if incognito {
        format!("Anonymous Window {window_number}")
    } else {
        format!("Window {window_number}")
    };
    let Some(first) = tab_titles
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return prefix;
    };
    if tab_titles.len() <= 1 {
        format!("{prefix} — {first}")
    } else {
        format!("{prefix} — {first} (+{})", tab_titles.len() - 1)
    }
}

/// Resolve the `config.toml` path, honoring `TERMON_CONFIG_PATH` when set.
pub fn resolve_config_path() -> PathBuf {
    std::env::var_os("TERMON_CONFIG_PATH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path)
}

/// Tracks which Tauri window currently displays each open terminal `session_id`.
#[derive(Debug, Default)]
pub struct SessionWindowRegistry {
    window_to_sessions: HashMap<String, Vec<String>>,
    session_to_window: HashMap<String, String>,
}

impl SessionWindowRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the list of sessions currently owned by `window_label`.
    ///
    /// Deduplicates `session_ids` while preserving order and transfers ownership away from any
    /// previous window that held one of those sessions.
    pub fn register_window_sessions(
        &mut self,
        window_label: impl Into<String>,
        session_ids: Vec<String>,
    ) {
        let label = window_label.into();

        // Remove stale mappings owned by this window before re-inserting.
        if let Some(previous) = self.window_to_sessions.remove(&label) {
            for sid in previous {
                if self.session_to_window.get(&sid).map(String::as_str) == Some(label.as_str()) {
                    self.session_to_window.remove(&sid);
                }
            }
        }

        let mut seen = HashSet::with_capacity(session_ids.len());
        let mut deduped = Vec::with_capacity(session_ids.len());

        for sid in session_ids {
            if !seen.insert(sid.clone()) {
                continue;
            }
            if let Some(prev_window) = self.session_to_window.insert(sid.clone(), label.clone()) {
                if prev_window != label {
                    if let Some(prev_list) = self.window_to_sessions.get_mut(&prev_window) {
                        prev_list.retain(|existing| existing != &sid);
                        if prev_list.is_empty() {
                            self.window_to_sessions.remove(&prev_window);
                        }
                    }
                }
            }
            deduped.push(sid);
        }

        if !deduped.is_empty() {
            self.window_to_sessions.insert(label, deduped);
        }
    }

    /// Remove a closed window and return all `session_id`s that were registered to it.
    pub fn unregister_window(&mut self, window_label: &str) -> Vec<String> {
        let removed = self
            .window_to_sessions
            .remove(window_label)
            .unwrap_or_default();
        for sid in &removed {
            if self.session_to_window.get(sid).map(String::as_str) == Some(window_label) {
                self.session_to_window.remove(sid);
            }
        }
        removed
    }

    /// Return the Tauri window label currently displaying `session_id`, if any.
    pub fn window_for_session(&self, session_id: &str) -> Option<&str> {
        self.session_to_window.get(session_id).map(String::as_str)
    }

    /// Return the ordered slice of `session_id`s registered to `window_label`.
    pub fn sessions_for_window(&self, window_label: &str) -> &[String] {
        self.window_to_sessions
            .get(window_label)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// Ensure a default `config.toml` exists at `path` before opening it in the system editor.
pub fn ensure_config_file_exists(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    save_config(path, &Config::default()).map_err(|err| {
        format!(
            "failed to write default config at `{}`: {err}",
            path.display()
        )
    })
}

fn to_local_socket_name(endpoint: &str) -> std::io::Result<Name<'_>> {
    #[cfg(unix)]
    {
        endpoint.to_fs_name::<GenericFilePath>()
    }
    #[cfg(windows)]
    {
        endpoint.to_ns_name::<GenericNamespaced>()
    }
}

async fn connect_ipc(endpoint: &str) -> std::io::Result<Stream> {
    let name = to_local_socket_name(endpoint)?;
    Stream::connect(name).await
}

#[cfg(target_os = "linux")]
fn probe_linux_systemd_run_daemon() -> Option<(PathBuf, bool)> {
    use std::sync::OnceLock;

    static PROBE: OnceLock<Option<(PathBuf, bool)>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            if std::env::var_os("TERMON_DISABLE_SYSTEMD_SCOPE")
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            {
                return None;
            }
            let has_user_bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS")
                .is_some_and(|v| !v.is_empty())
                || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| {
                    let base = PathBuf::from(dir);
                    base.join("bus").exists() || base.join("systemd/private").exists()
                });
            if !has_user_bus {
                return None;
            }

            let candidate = [
                Path::new("/usr/bin/systemd-run"),
                Path::new("/bin/systemd-run"),
            ]
            .into_iter()
            .find(|p| p.is_file())
            .map(Path::to_path_buf)
            .or_else(|| find_in_path_bin("systemd-run"))?;

            let avoid_ok = std::process::Command::new(&candidate)
                .args([
                    "--user",
                    "--scope",
                    "--quiet",
                    "--collect",
                    "-p",
                    "ManagedOOMPreference=avoid",
                    "--",
                    "/bin/true",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if avoid_ok {
                return Some((candidate, true));
            }

            let basic_ok = std::process::Command::new(&candidate)
                .args([
                    "--user",
                    "--scope",
                    "--quiet",
                    "--collect",
                    "--",
                    "/bin/true",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            basic_ok.then_some((candidate, false))
        })
        .clone()
}

fn spawn_termond_detached(endpoint: &str) -> Result<(), String> {
    let bin = discover_termond_binary();

    #[cfg(target_os = "linux")]
    let mut cmd = if let Some((systemd_run, supports_oom_avoid)) = probe_linux_systemd_run_daemon()
    {
        static DAEMON_SCOPE_SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = DAEMON_SCOPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let unit_name = format!("termon-daemon-{}-{seq}", std::process::id());
        let mut c = std::process::Command::new(systemd_run);
        c.args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            &format!("--unit={unit_name}"),
            "--description=Termon Background Daemon",
        ]);
        if supports_oom_avoid {
            c.args(["-p", "ManagedOOMPreference=avoid"]);
        }
        c.arg("--").arg(&bin);
        c
    } else {
        std::process::Command::new(&bin)
    };

    #[cfg(not(target_os = "linux"))]
    let mut cmd = std::process::Command::new(&bin);

    cmd.arg("--endpoint")
        .arg(endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and places `termond` in a new session so it
        // survives independently of the desktop UI process group.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    cmd.spawn()
        .map(|_child| ())
        .map_err(|err| format!("failed to spawn termond (`{}`): {err}", bin.display()))
}

async fn connect_or_spawn_daemon(endpoint: &str) -> Result<Stream, String> {
    match connect_ipc(endpoint).await {
        Ok(stream) => return Ok(stream),
        Err(initial_err) => {
            tracing::info!(
                endpoint,
                error = %initial_err,
                "termond not reachable; spawning detached daemon"
            );
        }
    }

    spawn_termond_detached(endpoint)?;

    let deadline = Instant::now() + DAEMON_SPAWN_TIMEOUT;
    let mut delay = Duration::from_millis(25);

    loop {
        let last_err = match connect_ipc(endpoint).await {
            Ok(stream) => return Ok(stream),
            Err(err) => err,
        };

        let now = Instant::now();
        if now >= deadline {
            return Err(format!(
                "timed out connecting to termond at `{endpoint}` after {}s: {last_err}",
                DAEMON_SPAWN_TIMEOUT.as_secs()
            ));
        }

        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(delay.min(remaining)).await;
        delay = (delay * 2).min(Duration::from_millis(200));
    }
}

/// Active multiplexed IPC connection to `termond`.
pub struct DaemonConnection {
    outbox_tx: mpsc::Sender<Vec<u8>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<DaemonResponse>>>>,
    next_request_id: AtomicU64,
    alive: Arc<AtomicBool>,
}

impl DaemonConnection {
    /// Wrap a connected `interprocess` [`Stream`] with background reader and writer tasks.
    pub fn from_stream(stream: Stream, sink: EventSink) -> Arc<Self> {
        let stream = Arc::new(stream);
        let (outbox_tx, mut outbox_rx) = mpsc::channel::<Vec<u8>>(OUTBOX_CAPACITY);
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<DaemonResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let (writer_closed_tx, mut writer_closed_rx) = tokio::sync::watch::channel(false);

        let writer_stream = Arc::clone(&stream);
        let writer_alive = Arc::clone(&alive);
        let writer_pending = Arc::clone(&pending);
        let writer_task = tokio::spawn(async move {
            let mut write_half = &*writer_stream;
            while let Some(wire) = outbox_rx.recv().await {
                if write_half.write_all(&wire).await.is_err() {
                    break;
                }
            }
            drop(outbox_rx);
            writer_alive.store(false, Ordering::SeqCst);
            if let Ok(mut map) = writer_pending.lock() {
                map.clear();
            }
            let _ = writer_closed_tx.send(true);
        });

        let reader_stream = Arc::clone(&stream);
        let reader_alive = Arc::clone(&alive);
        let reader_pending = Arc::clone(&pending);
        tokio::spawn(async move {
            let mut read_half = &*reader_stream;
            let mut buf = Vec::with_capacity(16 * 1024);
            let mut chunk = [0u8; 8192];
            let mut pty_coalesce: HashMap<String, Vec<u8>> = HashMap::new();
            let mut pty_last_emit: HashMap<String, tokio::time::Instant> = HashMap::new();
            let mut pty_flush_at: Option<tokio::time::Instant> = None;

            let emit_pty =
                |pane_id: String,
                 data: &[u8],
                 now: tokio::time::Instant,
                 last: &mut HashMap<String, tokio::time::Instant>| {
                    if data.is_empty() {
                        return;
                    }
                    let data_b64 = base64::engine::general_purpose::STANDARD.encode(data);
                    last.insert(pane_id.clone(), now);
                    sink(BridgeEvent::PtyData(PtyDataEvent { pane_id, data_b64 }));
                };

            let flush_all_pty =
                |pending_map: &mut HashMap<String, Vec<u8>>,
                 flush_at: &mut Option<tokio::time::Instant>,
                 last: &mut HashMap<String, tokio::time::Instant>| {
                    if pending_map.is_empty() {
                        *flush_at = None;
                        return;
                    }
                    let now = tokio::time::Instant::now();
                    for (pane_id, data) in pending_map.drain() {
                        emit_pty(pane_id, &data, now, last);
                    }
                    *flush_at = None;
                };

            loop {
                if *writer_closed_rx.borrow() {
                    break;
                }
                let flush_sleep = async {
                    if let Some(deadline) = pty_flush_at {
                        tokio::time::sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                let read_res = tokio::select! {
                    res = read_half.read(&mut chunk) => Some(res),
                    () = flush_sleep, if pty_flush_at.is_some() => {
                        flush_all_pty(&mut pty_coalesce, &mut pty_flush_at, &mut pty_last_emit);
                        None
                    }
                    changed = writer_closed_rx.changed() => {
                        if changed.is_err() || *writer_closed_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                };
                let Some(read_res) = read_res else {
                    continue;
                };
                match read_res {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }

                let mut protocol_error = false;
                loop {
                    match try_decode_frame(&buf) {
                        Ok(Some((frame, consumed))) => {
                            buf.drain(..consumed);
                            match frame {
                                Frame::Control(_) => match frame.decode_daemon_message() {
                                    Ok(DaemonMessage::Response { request_id, result }) => {
                                        let waiter = reader_pending
                                            .lock()
                                            .ok()
                                            .and_then(|mut map| map.remove(&request_id));
                                        if let Some(tx) = waiter {
                                            let _ = tx.send(result);
                                        }
                                    }
                                    Ok(DaemonMessage::Event(ev)) => {
                                        if matches!(ev, DaemonEvent::PtyOutputLagged { .. }) {
                                            flush_all_pty(
                                                &mut pty_coalesce,
                                                &mut pty_flush_at,
                                                &mut pty_last_emit,
                                            );
                                        }
                                        sink(BridgeEvent::DaemonEvent(Box::new(ev)));
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            error = %err,
                                            "failed to decode DaemonMessage control frame"
                                        );
                                    }
                                },
                                Frame::PtyData { pane_id, data } => {
                                    let now = tokio::time::Instant::now();
                                    let is_idle = !pty_coalesce.contains_key(&pane_id)
                                        && pty_last_emit.get(&pane_id).is_none_or(|t| {
                                            now.duration_since(*t) >= PTY_COALESCE_WINDOW
                                        });
                                    if is_idle && data.len() < PTY_COALESCE_MAX_BYTES {
                                        emit_pty(pane_id, &data, now, &mut pty_last_emit);
                                    } else {
                                        let entry =
                                            pty_coalesce.entry(pane_id.clone()).or_default();
                                        entry.extend_from_slice(&data);
                                        if entry.len() >= PTY_COALESCE_MAX_BYTES {
                                            let batch =
                                                pty_coalesce.remove(&pane_id).unwrap_or_default();
                                            emit_pty(pane_id, &batch, now, &mut pty_last_emit);
                                            if pty_coalesce.is_empty() {
                                                pty_flush_at = None;
                                            }
                                        } else if pty_flush_at.is_none() {
                                            pty_flush_at = Some(now + PTY_COALESCE_WINDOW);
                                        }
                                    }
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "malformed IPC frame from termond; closing connection"
                            );
                            protocol_error = true;
                            break;
                        }
                    }
                }

                if protocol_error {
                    break;
                }
            }

            flush_all_pty(&mut pty_coalesce, &mut pty_flush_at, &mut pty_last_emit);
            reader_alive.store(false, Ordering::SeqCst);
            writer_task.abort();
            if let Ok(mut map) = reader_pending.lock() {
                map.clear();
            }
        });

        Arc::new(Self {
            outbox_tx,
            pending,
            next_request_id: AtomicU64::new(1),
            alive,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && !self.outbox_tx.is_closed()
    }

    /// Send a correlated [`ClientRequest`] RPC and await its [`DaemonResponse`].
    pub async fn request(&self, request: ClientRequest) -> Result<DaemonResponse, String> {
        if !self.is_alive() {
            return Err("daemon connection is closed".to_string());
        }

        let request_id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
        let wire = encode_client_message(&ClientMessage::new(request_id, request))
            .map_err(|err| format!("failed to encode daemon request: {err}"))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| "daemon pending map lock poisoned".to_string())?;
            if !self.alive.load(Ordering::SeqCst) || self.outbox_tx.is_closed() {
                return Err("daemon connection is closed".to_string());
            }
            pending.insert(request_id, tx);
        }

        if self.outbox_tx.send(wire).await.is_err() {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&request_id);
            }
            return Err("failed to send request to termond: connection closed".to_string());
        }

        match tokio::time::timeout(RPC_REQUEST_TIMEOUT, rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => Err("termond connection closed before response arrived".to_string()),
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&request_id);
                }
                Err("timed out awaiting response from termond".to_string())
            }
        }
    }

    /// Write raw PTY stdin bytes to `pane_id` over the binary `0x02` wire frame.
    pub async fn write_pty(&self, pane_id: String, data: Vec<u8>) -> Result<(), String> {
        if !self.is_alive() {
            return Err("daemon connection is closed".to_string());
        }
        let wire = encode_frame(&Frame::PtyData { pane_id, data })
            .map_err(|err| format!("failed to encode PTY data frame: {err}"))?;
        self.outbox_tx
            .send(wire)
            .await
            .map_err(|_| "failed to write PTY data: termond connection closed".to_string())
    }
}

/// Shared lazy-reconnecting bridge between all Tauri windows and `termond`.
pub struct DaemonBridge {
    endpoint: String,
    connection: tokio::sync::Mutex<Option<Arc<DaemonConnection>>>,
}

impl DaemonBridge {
    pub fn new(endpoint: String) -> Self {
        Self {
            endpoint,
            connection: tokio::sync::Mutex::new(None),
        }
    }

    pub async fn ensure_connected(&self, sink: EventSink) -> Result<Arc<DaemonConnection>, String> {
        let mut guard = self.connection.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.is_alive() {
                return Ok(Arc::clone(existing));
            }
        }

        let stream = connect_or_spawn_daemon(&self.endpoint).await?;
        let conn = DaemonConnection::from_stream(stream, sink);
        *guard = Some(Arc::clone(&conn));
        Ok(conn)
    }

    pub async fn request(
        &self,
        sink: EventSink,
        request: ClientRequest,
    ) -> Result<DaemonResponse, String> {
        let conn = self.ensure_connected(sink).await?;
        conn.request(request).await
    }

    pub async fn write_pty(
        &self,
        sink: EventSink,
        pane_id: String,
        data: Vec<u8>,
    ) -> Result<(), String> {
        let conn = self.ensure_connected(sink).await?;
        conn.write_pty(pane_id, data).await
    }
}

/// Managed Tauri state shared across all Termon desktop windows.
pub struct AppState {
    pub bridge: Arc<DaemonBridge>,
    pub session_registry: Mutex<SessionWindowRegistry>,
    pub window_modes: Mutex<HashMap<String, bool>>,
    pub window_order: Mutex<Vec<String>>,
    pub window_mru: Mutex<Vec<String>>,
    pub closing_windows: Mutex<HashSet<String>>,
    pub window_tab_titles: Mutex<HashMap<String, Vec<String>>>,
    pub last_focused_window: Mutex<Option<String>>,
    pub active_drop_preview_window: Mutex<Option<String>>,
    pub launch_options: Mutex<HashMap<String, LaunchOptions>>,
    pub next_window_seq: AtomicU64,
}

impl AppState {
    pub fn new() -> Self {
        Self::with_launch_options(LaunchOptions::default())
    }

    pub fn with_launch_options(launch_options: LaunchOptions) -> Self {
        let mut modes = HashMap::new();
        modes.insert("main".to_string(), launch_options.incognito);
        let mut launches = HashMap::new();
        launches.insert("main".to_string(), launch_options);
        Self {
            bridge: Arc::new(DaemonBridge::new(resolve_ipc_endpoint())),
            session_registry: Mutex::new(SessionWindowRegistry::new()),
            window_modes: Mutex::new(modes),
            window_order: Mutex::new(vec!["main".to_string()]),
            window_mru: Mutex::new(vec!["main".to_string()]),
            closing_windows: Mutex::new(HashSet::new()),
            window_tab_titles: Mutex::new(HashMap::new()),
            last_focused_window: Mutex::new(Some("main".to_string())),
            active_drop_preview_window: Mutex::new(None),
            launch_options: Mutex::new(launches),
            next_window_seq: AtomicU64::new(1),
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

fn app_event_sink(app: AppHandle) -> EventSink {
    Arc::new(move |event| match event {
        BridgeEvent::PtyData(payload) => {
            if let Err(err) = app.emit(EVENT_PTY_DATA, payload) {
                tracing::debug!(error = %err, "failed to emit termon://pty-data");
            }
        }
        BridgeEvent::DaemonEvent(ev) => {
            if let Err(err) = app.emit(EVENT_DAEMON_EVENT, *ev) {
                tracing::debug!(error = %err, "failed to emit termon://daemon-event");
            }
        }
    })
}

/// Send a control [`ClientRequest`] RPC to `termond` and return its [`DaemonResponse`].
///
/// Frontend invoke: `invoke("daemon_request", { request })`.
#[tauri::command]
async fn daemon_request(
    state: State<'_, AppState>,
    app: AppHandle,
    request: ClientRequest,
) -> Result<DaemonResponse, String> {
    state.bridge.request(app_event_sink(app), request).await
}

/// Write base64-encoded raw bytes directly to a live PTY pane in `termond`.
///
/// Frontend invoke: `invoke("pty_write", { paneId, dataB64 })`.
#[tauri::command]
async fn pty_write(
    state: State<'_, AppState>,
    app: AppHandle,
    pane_id: String,
    data_b64: String,
) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data_b64)
        .map_err(|err| format!("invalid base64 in pty_write: {err}"))?;
    if bytes.is_empty() {
        return Ok(());
    }
    state
        .bridge
        .write_pty(app_event_sink(app), pane_id, bytes)
        .await
}

fn is_window_incognito(app: &AppHandle, state: &AppState, label: &str) -> bool {
    if let Ok(modes) = state.window_modes.lock() {
        if let Some(&incognito) = modes.get(label) {
            return incognito;
        }
    }
    app.get_webview_window(label)
        .and_then(|win| win.url().ok())
        .map(|url| parse_window_mode_from_query(label, url.as_str()).incognito)
        .unwrap_or(false)
}

fn spawn_termon_window(
    app: &AppHandle,
    state: &AppState,
    incognito: bool,
    launch_opts: Option<LaunchOptions>,
) -> Result<String, String> {
    spawn_termon_window_at(app, state, incognito, launch_opts, None)
}

fn spawn_termon_window_at(
    app: &AppHandle,
    state: &AppState,
    incognito: bool,
    launch_opts: Option<LaunchOptions>,
    logical_pos: Option<(f64, f64)>,
) -> Result<String, String> {
    let seq = state.next_window_seq.fetch_add(1, Ordering::SeqCst);
    let label = if incognito {
        format!("incognito-{seq}")
    } else {
        format!("window-{seq}")
    };
    let url = if incognito {
        WebviewUrl::App(PathBuf::from("index.html?incognito=1"))
    } else {
        WebviewUrl::App(PathBuf::from("index.html"))
    };
    let app_name = resolve_app_display_name();
    let title = if incognito {
        format!("{app_name} (Incognito)")
    } else {
        app_name
    };

    if let Ok(mut modes) = state.window_modes.lock() {
        modes.insert(label.clone(), incognito);
    }
    if let Ok(mut order) = state.window_order.lock() {
        if !order.contains(&label) {
            order.push(label.clone());
        }
    }
    if let Ok(mut mru) = state.window_mru.lock() {
        mru.retain(|item| item != &label);
        mru.insert(0, label.clone());
    }
    if let Some(opts) = launch_opts {
        if let Ok(mut launches) = state.launch_options.lock() {
            launches.insert(label.clone(), opts);
        }
    }

    let mut builder = WebviewWindowBuilder::new(app, &label, url)
        .title(title)
        .inner_size(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
        .min_inner_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
        .transparent(true)
        .resizable(true);
    if let Some((x, y)) = logical_pos {
        builder = builder.position(x.max(0.0), y.max(0.0));
    }
    let build_res = builder.build();

    match build_res {
        Ok(win) => {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            Ok(label)
        }
        Err(err) => {
            if let Ok(mut modes) = state.window_modes.lock() {
                modes.remove(&label);
            }
            if let Ok(mut order) = state.window_order.lock() {
                order.retain(|item| item != &label);
            }
            if let Ok(mut launches) = state.launch_options.lock() {
                launches.remove(&label);
            }
            Err(format!("failed to create window `{label}`: {err}"))
        }
    }
}

fn find_target_normal_window(app: &AppHandle, state: &AppState) -> Option<String> {
    let focused_candidate = state
        .last_focused_window
        .lock()
        .ok()
        .and_then(|g| g.clone());
    if let Some(label) = focused_candidate {
        if app.get_webview_window(&label).is_some() && !is_window_incognito(app, state, &label) {
            return Some(label);
        }
    }

    if let Ok(order) = state.window_order.lock() {
        for label in order.iter() {
            if app.get_webview_window(label).is_some() && !is_window_incognito(app, state, label) {
                return Some(label.clone());
            }
        }
    }

    app.webview_windows()
        .into_keys()
        .find(|label| !is_window_incognito(app, state, label))
}

fn handle_external_launch_in_primary(app: &AppHandle, launch: LaunchOptions) {
    let state = app.state::<AppState>();
    let home = current_home_dir();
    if should_open_new_window_on_external_launch(&launch, home.as_deref()) {
        let incognito = launch.incognito;
        if let Err(err) = spawn_termon_window(app, &state, incognito, Some(launch)) {
            tracing::warn!(error = %err, "failed to spawn window for external launch");
        }
        return;
    }

    if let Some(target_label) = find_target_normal_window(app, &state) {
        if let Some(window) = app.get_webview_window(&target_label) {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
        let payload = OpenNewTabEvent {
            target_window: target_label.clone(),
            cwd: launch.cwd,
            command: launch.command,
        };
        if let Err(err) = app.emit_to(&target_label, EVENT_OPEN_NEW_TAB, payload) {
            tracing::warn!(
                error = %err,
                window = %target_label,
                "failed to emit open-new-tab to existing window"
            );
        }
    } else if let Err(err) = spawn_termon_window(app, &state, false, Some(launch)) {
        tracing::warn!(error = %err, "failed to spawn fallback normal window for external launch");
    }
}

/// Attempt to forward `launch` to an already-running primary Termon UI instance.
///
/// Returns `true` if the existing instance accepted the launch request.
pub fn try_forward_to_existing_instance(endpoint: &str, launch: &LaunchOptions) -> bool {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    rt.block_on(async {
        let fut = async {
            let stream = connect_ipc(endpoint).await.ok()?;
            let mut line = serde_json::to_vec(launch).ok()?;
            line.push(b'\n');
            let mut writer = &stream;
            writer.write_all(&line).await.ok()?;
            writer.flush().await.ok()?;

            let mut reader = &stream;
            let mut ack = [0u8; 8];
            let n = reader.read(&mut ack).await.ok()?;
            if n > 0 && ack[..n].starts_with(b"OK") {
                Some(())
            } else {
                None
            }
        };
        tokio::time::timeout(SINGLE_INSTANCE_TIMEOUT, fut)
            .await
            .ok()
            .flatten()
            .is_some()
    })
}

async fn bind_ui_single_instance_listener(endpoint: &str) -> std::io::Result<Listener> {
    #[cfg(unix)]
    {
        let path = Path::new(endpoint);
        if path.exists() {
            // Only remove stale socket files if nothing is actively accepting connections.
            if connect_ipc(endpoint).await.is_err() {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    let name = to_local_socket_name(endpoint)?;
    let listener = ListenerOptions::new().name(name).create_tokio()?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            std::fs::set_permissions(Path::new(endpoint), std::fs::Permissions::from_mode(0o600));
    }

    Ok(listener)
}

fn spawn_single_instance_listener(app: AppHandle, endpoint: String) {
    tauri::async_runtime::spawn(async move {
        let listener = match bind_ui_single_instance_listener(&endpoint).await {
            Ok(l) => l,
            Err(err) => {
                tracing::debug!(
                    endpoint = %endpoint,
                    error = %err,
                    "single-instance UI listener unavailable"
                );
                return;
            }
        };

        loop {
            let Ok(stream) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(25)).await;
                continue;
            };
            let app_clone = app.clone();
            tauri::async_runtime::spawn(async move {
                let mut reader = &stream;
                let mut buf = Vec::with_capacity(512);
                let mut chunk = [0u8; 512];
                let read_res = tokio::time::timeout(SINGLE_INSTANCE_TIMEOUT, async {
                    loop {
                        let n = reader.read(&mut chunk).await.ok()?;
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.contains(&b'\n') || buf.len() > 64 * 1024 {
                            break;
                        }
                    }
                    Some(())
                })
                .await;

                if read_res.is_ok() {
                    let line = buf.split(|&b| b == b'\n').next().unwrap_or(&[]);
                    if let Ok(launch) = serde_json::from_slice::<LaunchOptions>(line) {
                        handle_external_launch_in_primary(&app_clone, launch);
                        let mut writer = &stream;
                        let _ = writer.write_all(b"OK\n").await;
                        let _ = writer.flush().await;
                    }
                }
            });
        }
    });
}

/// Atomically decide whether an emptied window should auto-close.
///
/// Returns `true` and marks `current_label` as closing only when at least one other live,
/// non-closing window exists — preventing concurrent close calls from closing the last window.
pub fn should_close_empty_window(
    current_label: &str,
    live_labels: &HashSet<String>,
    closing_windows: &mut HashSet<String>,
) -> bool {
    closing_windows.retain(|label| live_labels.contains(label));
    if closing_windows.contains(current_label) {
        return false;
    }
    let has_other_live_window = live_labels
        .iter()
        .any(|label| label != current_label && !closing_windows.contains(label));
    if has_other_live_window {
        closing_windows.insert(current_label.to_string());
        true
    } else {
        false
    }
}

/// Close the calling window if at least one other Termon window is currently open.
///
/// Returns `true` if this window was closed, or `false` if it is the last remaining window
/// (in which case the caller stays open and renders the empty-state view).
///
/// Frontend invoke: `invoke("close_window_if_others_exist")`.
#[tauri::command]
async fn close_window_if_others_exist(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let current_label = window.label().to_string();
    let should_close = {
        let live_labels: HashSet<String> = app.webview_windows().keys().cloned().collect();
        let mut closing = state
            .closing_windows
            .lock()
            .map_err(|_| "closing windows lock poisoned".to_string())?;
        should_close_empty_window(&current_label, &live_labels, &mut closing)
    };

    if !should_close {
        return Ok(false);
    }

    if let Err(err) = window.destroy() {
        if let Ok(mut closing) = state.closing_windows.lock() {
            closing.remove(&current_label);
        }
        return Err(format!(
            "failed to close empty window `{current_label}`: {err}"
        ));
    }
    Ok(true)
}

/// Spawn a new normal or incognito Termon desktop window sharing the daemon bridge.
///
/// Frontend invoke: `invoke("open_new_window", { incognito, cwd })`.
#[tauri::command]
async fn open_new_window(
    app: AppHandle,
    state: State<'_, AppState>,
    incognito: bool,
    cwd: Option<String>,
) -> Result<String, String> {
    let trimmed_cwd = cwd.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let launch_opts = trimmed_cwd.map(|dir| LaunchOptions {
        cwd: Some(dir),
        incognito,
        explicit_launch: true,
        ..Default::default()
    });
    spawn_termon_window(&app, &state, incognito, launch_opts)
}

/// Return `true` if `path` looks like a macOS executable/package bundle directory
/// (such as `.app`, `.workflow`, `.pkg`, or a directory containing `Contents/Info.plist`).
pub fn is_macos_bundle_dir(path: &Path) -> bool {
    const BUNDLE_EXTS: &[&str] = &[
        "app",
        "workflow",
        "action",
        "pkg",
        "prefpane",
        "command",
        "framework",
        "bundle",
    ];
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if BUNDLE_EXTS
            .iter()
            .any(|bundle_ext| ext.eq_ignore_ascii_case(bundle_ext))
        {
            return true;
        }
    }
    path.join("Contents").join("Info.plist").exists()
}

/// Validate that `path` is a non-empty path pointing to an existing directory.
///
/// Rejects regular files/executables and macOS bundle directories so untrusted paths
/// (for example from OSC 7 CWD updates) cannot be executed via `open::that_detached`.
pub fn validate_folder_path(path: &str) -> Result<PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("path must not be empty".to_string());
    }
    let target = PathBuf::from(trimmed);
    if !target.exists() {
        return Err(format!("path does not exist: {trimmed}"));
    }
    if !target.is_dir() {
        return Err(format!("path is not a directory: {trimmed}"));
    }
    if is_macos_bundle_dir(&target)
        || std::fs::canonicalize(&target)
            .map(|canon| is_macos_bundle_dir(&canon))
            .unwrap_or(false)
    {
        return Err(format!(
            "refusing to open bundle directory as folder: {trimmed}"
        ));
    }
    Ok(target)
}

/// Open a local directory in the OS file manager (`xdg-open`, `open`, or Windows Explorer).
///
/// Frontend invoke: `invoke("open_folder_in_file_manager", { path })`.
#[tauri::command]
async fn open_folder_in_file_manager(path: String) -> Result<(), String> {
    let target = validate_folder_path(&path)?;
    open::that_detached(&target).map_err(|err| {
        format!(
            "failed to open folder `{}` in file manager: {err}",
            target.display()
        )
    })
}

/// Validate that `url` is a safe external web URL (`http://` or `https://` only).
///
/// Rejects local file URIs (`file://`), `javascript:`, custom OS protocol handlers,
/// and URLs containing whitespace or control characters.
pub fn validate_external_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty".to_string());
    }
    if trimmed.len() > 4096 {
        return Err("URL exceeds maximum allowed length".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL contains invalid control or whitespace characters".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    let after_scheme = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return Err("only http:// and https:// URLs can be opened".to_string());
    };
    let host_part = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if host_part.is_empty() {
        return Err("URL must include a hostname".to_string());
    }
    Ok(trimmed.to_string())
}

/// Open an external `http://` or `https://` URL in the OS default browser.
///
/// Frontend invoke: `invoke("open_external_url", { url })`.
#[tauri::command]
async fn open_external_url(url: String) -> Result<(), String> {
    let safe_url = validate_external_url(&url)?;
    open::that_detached(&safe_url)
        .map_err(|err| format!("failed to open external URL `{safe_url}`: {err}"))
}

/// Ensure `config.toml` exists with defaults, then open it in the OS default text editor.
///
/// Frontend invoke: `invoke("open_config_file")`.
#[tauri::command]
async fn open_config_file() -> Result<(), String> {
    let config_path = resolve_config_path();
    ensure_config_file_exists(&config_path)?;
    open::that_detached(&config_path).map_err(|err| {
        format!(
            "failed to open config file `{}`: {err}",
            config_path.display()
        )
    })
}

/// Register the list of open `session_ids` (and optional display titles) currently hosted in the calling window.
///
/// Always uses the authoritative Tauri `window.label()` rather than trusting a caller-supplied label.
///
/// Frontend invoke: `invoke("register_window_sessions", { windowLabel, sessionIds, tabTitles })`.
#[tauri::command]
async fn register_window_sessions(
    window: WebviewWindow,
    state: State<'_, AppState>,
    #[allow(unused_variables)] window_label: Option<String>,
    session_ids: Vec<String>,
    tab_titles: Option<Vec<String>>,
) -> Result<(), String> {
    let authoritative_label = window.label().to_string();
    {
        let mut registry = state
            .session_registry
            .lock()
            .map_err(|_| "session registry lock poisoned".to_string())?;
        registry.register_window_sessions(authoritative_label.clone(), session_ids);
    }
    if let Some(titles) = tab_titles {
        if let Ok(mut map) = state.window_tab_titles.lock() {
            map.insert(authoritative_label.clone(), titles);
        }
    }
    if let Ok(mut order) = state.window_order.lock() {
        if !order.contains(&authoritative_label) {
            order.push(authoritative_label);
        }
    }
    Ok(())
}

/// Return metadata for all currently open Termon windows in creation order.
///
/// Frontend invoke: `invoke("list_windows")`.
#[tauri::command]
async fn list_windows(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<WindowInfo>, String> {
    let current_label = window.label().to_string();
    let live_labels: HashSet<String> = app.webview_windows().keys().cloned().collect();

    let ordered_labels: Vec<String> = {
        let mut order = state
            .window_order
            .lock()
            .map_err(|_| "window order lock poisoned".to_string())?;
        order.retain(|label| live_labels.contains(label));
        for label in &live_labels {
            if !order.contains(label) {
                order.push(label.clone());
            }
        }
        order.clone()
    };

    let focused_label = state
        .last_focused_window
        .lock()
        .ok()
        .and_then(|g| g.clone());
    let titles_snapshot = state
        .window_tab_titles
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let registry = state
        .session_registry
        .lock()
        .map_err(|_| "session registry lock poisoned".to_string())?;

    let mut result = Vec::with_capacity(ordered_labels.len());
    for (idx, label) in ordered_labels.into_iter().enumerate() {
        let incognito = is_window_incognito(&app, &state, &label);
        let session_count = registry.sessions_for_window(&label).len();
        let tab_titles = titles_snapshot
            .get(&label)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let title = format_window_display_title(idx + 1, tab_titles, incognito);
        result.push(WindowInfo {
            is_current: label == current_label,
            is_focused: focused_label.as_deref() == Some(label.as_str()),
            label,
            title,
            incognito,
            session_count,
        });
    }
    Ok(result)
}

fn resolve_physical_cursor(
    app: &AppHandle,
    source_window: &WebviewWindow,
    client_x: f64,
    client_y: f64,
) -> Option<(f64, f64)> {
    if let Ok(pos) = app.cursor_position() {
        return Some((pos.x, pos.y));
    }
    let inner = source_window.inner_position().ok()?;
    let scale = source_window.scale_factor().unwrap_or(1.0);
    Some((
        inner.x as f64 + client_x * scale,
        inner.y as f64 + client_y * scale,
    ))
}

fn find_tab_drop_target_at_cursor(
    app: &AppHandle,
    state: &AppState,
    source_label: &str,
    cursor_x: f64,
    cursor_y: f64,
) -> Option<TabDropHoverTarget> {
    let source_incognito = is_window_incognito(app, state, source_label);
    let live_windows = app.webview_windows();
    let live_labels: HashSet<String> = live_windows.keys().cloned().collect();

    let ordered_labels: Vec<String> = {
        let mut order = state.window_order.lock().ok()?;
        order.retain(|label| live_labels.contains(label));
        for label in &live_labels {
            if !order.contains(label) {
                order.push(label.clone());
            }
        }
        order.clone()
    };

    let titles_snapshot = state
        .window_tab_titles
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    // Build candidate list in MRU z-order (most recently focused window first), with creation order fallback.
    let mru_candidates: Vec<String> = {
        let mut candidates = Vec::with_capacity(ordered_labels.len());
        if let Ok(mru) = state.window_mru.lock() {
            for label in mru.iter() {
                if live_labels.contains(label) && !candidates.contains(label) {
                    candidates.push(label.clone());
                }
            }
        }
        for label in ordered_labels.iter().rev() {
            if !candidates.contains(label) {
                candidates.push(label.clone());
            }
        }
        candidates
    };

    for label in mru_candidates {
        if label == source_label {
            continue;
        }
        if is_window_incognito(app, state, &label) != source_incognito {
            continue;
        }
        let Some(win) = live_windows.get(&label) else {
            continue;
        };
        if win.is_minimized().unwrap_or(false) || !win.is_visible().unwrap_or(true) {
            continue;
        }
        let Ok(outer_pos) = win.outer_position() else {
            continue;
        };
        let Ok(outer_size) = win.outer_size() else {
            continue;
        };
        let inner_y = win
            .inner_position()
            .map(|p| p.y as f64)
            .unwrap_or(outer_pos.y as f64);
        let scale = win.scale_factor().unwrap_or(1.0);
        let rect = WindowDropRect {
            outer_x: outer_pos.x as f64,
            outer_y: outer_pos.y as f64,
            outer_width: outer_size.width as f64,
            outer_height: outer_size.height as f64,
            inner_y,
            scale_factor: scale,
        };
        if point_in_window_tab_drop_zone(cursor_x, cursor_y, &rect) {
            let window_num = ordered_labels
                .iter()
                .position(|l| l == &label)
                .map(|i| i + 1)
                .unwrap_or(1);
            let tab_titles = titles_snapshot
                .get(&label)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let title = format_window_display_title(window_num, tab_titles, source_incognito);
            return Some(TabDropHoverTarget { label, title });
        }
    }
    None
}

fn set_tab_drop_preview_target(
    app: &AppHandle,
    state: &AppState,
    next_target: Option<&str>,
    tab_title: Option<String>,
) {
    let prev_target = {
        let Ok(mut guard) = state.active_drop_preview_window.lock() else {
            return;
        };
        let prev = guard.clone();
        *guard = next_target.map(str::to_owned);
        prev
    };

    if let Some(prev) = prev_target {
        if next_target != Some(prev.as_str()) {
            let _ = app.emit_to(
                &prev,
                EVENT_TAB_DROP_PREVIEW,
                TabDropPreviewEvent {
                    target_window: prev.clone(),
                    active: false,
                    tab_title: None,
                },
            );
        }
    }

    if let Some(target) = next_target {
        let _ = app.emit_to(
            target,
            EVENT_TAB_DROP_PREVIEW,
            TabDropPreviewEvent {
                target_window: target.to_string(),
                active: true,
                tab_title,
            },
        );
    }
}

/// Update cross-window tab drop hover feedback while dragging a tab and return the hovered window, if any.
///
/// Frontend invoke: `invoke("update_tab_drag_hover", { tabTitle, clientX, clientY })`.
#[tauri::command]
async fn update_tab_drag_hover(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    tab_title: String,
    client_x: f64,
    client_y: f64,
) -> Result<Option<TabDropHoverTarget>, String> {
    let source_label = window.label().to_string();
    let target = resolve_physical_cursor(&app, &window, client_x, client_y)
        .and_then(|(cx, cy)| find_tab_drop_target_at_cursor(&app, &state, &source_label, cx, cy));
    set_tab_drop_preview_target(
        &app,
        &state,
        target.as_ref().map(|t| t.label.as_str()),
        Some(tab_title),
    );
    Ok(target)
}

/// Clear any active cross-window tab drop preview highlight.
///
/// Frontend invoke: `invoke("clear_tab_drag_hover")`.
#[tauri::command]
async fn clear_tab_drag_hover(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    set_tab_drop_preview_target(&app, &state, None, None);
    Ok(())
}

/// Complete a cross-window tab drag on pointer release:
/// - If released over another same-mode Termon window's tab bar zone, merges the live tab into it.
/// - Otherwise, if `can_detach_new_window` is true, detaches the live tab into a new window near the cursor.
///
/// Frontend invoke: `invoke("complete_cross_window_tab_drag", { sessionId, canDetachNewWindow, clientX, clientY })`.
#[tauri::command]
async fn complete_cross_window_tab_drag(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    can_detach_new_window: bool,
    client_x: f64,
    client_y: f64,
) -> Result<CrossWindowDropResult, String> {
    set_tab_drop_preview_target(&app, &state, None, None);
    let source_label = window.label().to_string();
    let cursor = resolve_physical_cursor(&app, &window, client_x, client_y);

    if let Some((cx, cy)) = cursor {
        if let Some(target) = find_tab_drop_target_at_cursor(&app, &state, &source_label, cx, cy) {
            if let Some(target_win) = app.get_webview_window(&target.label) {
                app.emit_to(
                    &target.label,
                    EVENT_ADOPT_SESSIONS,
                    AdoptSessionsEvent {
                        target_window: target.label.clone(),
                        session_ids: vec![session_id.clone()],
                        activate_session_id: Some(session_id.clone()),
                    },
                )
                .map_err(|err| {
                    format!("failed to emit adopt-sessions to `{}`: {err}", target.label)
                })?;

                app.emit_to(
                    &source_label,
                    EVENT_DETACH_SESSIONS,
                    DetachSessionsEvent {
                        target_window: source_label.clone(),
                        session_ids: vec![session_id],
                        close_if_empty: true,
                        force_close_window: false,
                    },
                )
                .map_err(|err| {
                    format!("failed to emit detach-sessions to `{source_label}`: {err}")
                })?;

                let _ = target_win.unminimize();
                let _ = target_win.show();
                let _ = target_win.set_focus();

                return Ok(CrossWindowDropResult {
                    action: "merged".to_string(),
                    target_label: Some(target.label),
                });
            }
        }
    }

    if can_detach_new_window {
        let incognito = is_window_incognito(&app, &state, &source_label);
        let scale = window.scale_factor().unwrap_or(1.0).max(0.5);
        let drop_pos =
            cursor.map(|(cx, cy)| ((cx / scale - 160.0).max(0.0), (cy / scale - 24.0).max(0.0)));
        let launch = LaunchOptions {
            incognito,
            explicit_launch: true,
            adopt_session_ids: vec![session_id.clone()],
            ..Default::default()
        };
        let new_label = spawn_termon_window_at(&app, &state, incognito, Some(launch), drop_pos)?;
        app.emit_to(
            &source_label,
            EVENT_DETACH_SESSIONS,
            DetachSessionsEvent {
                target_window: source_label.clone(),
                session_ids: vec![session_id],
                close_if_empty: false,
                force_close_window: false,
            },
        )
        .map_err(|err| format!("failed to emit detach-sessions to `{source_label}`: {err}"))?;

        return Ok(CrossWindowDropResult {
            action: "detached".to_string(),
            target_label: Some(new_label),
        });
    }

    Ok(CrossWindowDropResult {
        action: "none".to_string(),
        target_label: None,
    })
}

/// Move a live session tab from the calling window into another open Termon window without restarting the shell.
///
/// Frontend invoke: `invoke("move_session_to_window", { sessionId, targetWindowLabel })`.
#[tauri::command]
async fn move_session_to_window(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    target_window_label: String,
) -> Result<bool, String> {
    let source_label = window.label().to_string();
    if source_label == target_window_label {
        return Ok(false);
    }

    let Some(target_win) = app.get_webview_window(&target_window_label) else {
        return Err(format!("target window `{target_window_label}` not found"));
    };

    let source_incognito = is_window_incognito(&app, &state, &source_label);
    let target_incognito = is_window_incognito(&app, &state, &target_window_label);
    if source_incognito != target_incognito {
        return Err("cannot move tabs between normal and anonymous windows".to_string());
    }

    app.emit_to(
        &target_window_label,
        EVENT_ADOPT_SESSIONS,
        AdoptSessionsEvent {
            target_window: target_window_label.clone(),
            session_ids: vec![session_id.clone()],
            activate_session_id: Some(session_id.clone()),
        },
    )
    .map_err(|err| format!("failed to emit adopt-sessions to `{target_window_label}`: {err}"))?;

    app.emit_to(
        &source_label,
        EVENT_DETACH_SESSIONS,
        DetachSessionsEvent {
            target_window: source_label.clone(),
            session_ids: vec![session_id],
            close_if_empty: true,
            force_close_window: false,
        },
    )
    .map_err(|err| format!("failed to emit detach-sessions to `{source_label}`: {err}"))?;

    let _ = target_win.unminimize();
    let _ = target_win.show();
    let _ = target_win.set_focus();
    Ok(true)
}

/// Detach a live session tab from the calling window into a brand-new Termon window without restarting the shell.
///
/// Frontend invoke: `invoke("detach_session_to_new_window", { sessionId })`.
#[tauri::command]
async fn detach_session_to_new_window(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<String, String> {
    let source_label = window.label().to_string();
    let incognito = is_window_incognito(&app, &state, &source_label);

    let launch = LaunchOptions {
        incognito,
        explicit_launch: true,
        adopt_session_ids: vec![session_id.clone()],
        ..Default::default()
    };

    let new_label = spawn_termon_window(&app, &state, incognito, Some(launch))?;

    app.emit_to(
        &source_label,
        EVENT_DETACH_SESSIONS,
        DetachSessionsEvent {
            target_window: source_label.clone(),
            session_ids: vec![session_id],
            close_if_empty: false,
            force_close_window: false,
        },
    )
    .map_err(|err| format!("failed to emit detach-sessions to `{source_label}`: {err}"))?;

    Ok(new_label)
}

/// Pull all live terminal tabs from every other same-mode Termon window into the calling window
/// and cleanly close the emptied windows without killing any running shells.
///
/// Frontend invoke: `invoke("merge_all_windows")`.
#[tauri::command]
async fn merge_all_windows(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<usize, String> {
    let target_label = window.label().to_string();
    let target_incognito = is_window_incognito(&app, &state, &target_label);

    let live_labels: HashSet<String> = app.webview_windows().keys().cloned().collect();
    let ordered_other_labels: Vec<String> = {
        let mut order = state
            .window_order
            .lock()
            .map_err(|_| "window order lock poisoned".to_string())?;
        order.retain(|label| live_labels.contains(label));
        for label in &live_labels {
            if !order.contains(label) {
                order.push(label.clone());
            }
        }
        order
            .iter()
            .filter(|label| {
                label.as_str() != target_label.as_str()
                    && is_window_incognito(&app, &state, label) == target_incognito
            })
            .cloned()
            .collect()
    };

    if ordered_other_labels.is_empty() {
        return Ok(0);
    }

    let mut per_source_sessions: Vec<(String, Vec<String>)> = Vec::new();
    let mut all_adopted: Vec<String> = Vec::new();
    {
        let registry = state
            .session_registry
            .lock()
            .map_err(|_| "session registry lock poisoned".to_string())?;
        for other_label in &ordered_other_labels {
            let sids = registry.sessions_for_window(other_label).to_vec();
            all_adopted.extend(sids.iter().cloned());
            per_source_sessions.push((other_label.clone(), sids));
        }
    }

    if !all_adopted.is_empty() {
        app.emit_to(
            &target_label,
            EVENT_ADOPT_SESSIONS,
            AdoptSessionsEvent {
                target_window: target_label.clone(),
                session_ids: all_adopted.clone(),
                activate_session_id: None,
            },
        )
        .map_err(|err| format!("failed to emit adopt-sessions to `{target_label}`: {err}"))?;
    }

    for (other_label, sids) in per_source_sessions {
        let _ = app.emit_to(
            &other_label,
            EVENT_DETACH_SESSIONS,
            DetachSessionsEvent {
                target_window: other_label.clone(),
                session_ids: sids,
                close_if_empty: true,
                force_close_window: true,
            },
        );
    }

    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    Ok(all_adopted.len())
}

/// Focus the Tauri window holding `session_id` and emit `termon://focus-session` to it.
///
/// Frontend invoke: `invoke("focus_window_with_session", { sessionId })`.
#[tauri::command]
async fn focus_window_with_session(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<bool, String> {
    let target_label = {
        let registry = state
            .session_registry
            .lock()
            .map_err(|_| "session registry lock poisoned".to_string())?;
        registry.window_for_session(&session_id).map(str::to_owned)
    };

    let Some(label) = target_label else {
        return Ok(false);
    };

    let Some(window) = app.get_webview_window(&label) else {
        if let Ok(mut registry) = state.session_registry.lock() {
            registry.unregister_window(&label);
        }
        return Ok(false);
    };

    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();

    app.emit_to(
        &label,
        EVENT_FOCUS_SESSION,
        FocusSessionEvent {
            target_window: label.clone(),
            session_id,
        },
    )
    .map_err(|err| format!("failed to emit focus-session event to `{label}`: {err}"))?;

    Ok(true)
}

/// Return the calling window's label and whether it is an incognito window.
///
/// Frontend invoke: `invoke("get_window_mode")`.
#[tauri::command]
async fn get_window_mode(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<WindowMode, String> {
    let label = window.label().to_string();

    if let Ok(modes) = state.window_modes.lock() {
        if let Some(&incognito) = modes.get(&label) {
            return Ok(WindowMode { label, incognito });
        }
    }

    let url = window
        .url()
        .map_err(|err| format!("failed to inspect window URL: {err}"))?;
    Ok(parse_window_mode_from_query(label, url.as_str()))
}

/// Consume one-shot CLI/window launch options (`cwd`, `-e` command, `--incognito`, `adopt_session_ids`) for the calling window.
///
/// Frontend invoke: `invoke("get_launch_options")`.
#[tauri::command]
async fn get_launch_options(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<LaunchOptions, String> {
    let mut guard = state
        .launch_options
        .lock()
        .map_err(|_| "launch options lock poisoned".to_string())?;
    Ok(guard.remove(window.label()).unwrap_or_default())
}

/// Inspect whether Termon is currently configured as the OS default terminal.
///
/// Frontend invoke: `invoke("get_default_terminal_status")`.
#[tauri::command]
async fn get_default_terminal_status() -> Result<DefaultTerminalStatus, String> {
    tokio::task::spawn_blocking(query_default_terminal_status)
        .await
        .map_err(|err| format!("failed to check default terminal status: {err}"))
}

/// Configure Termon as the OS default terminal (GNOME, KDE/Dolphin, XFCE, XDG on Linux; Settings on Windows).
///
/// Frontend invoke: `invoke("set_as_default_terminal")`.
#[tauri::command]
async fn set_as_default_terminal() -> Result<DefaultTerminalStatus, String> {
    tokio::task::spawn_blocking(apply_set_as_default_terminal)
        .await
        .map_err(|err| format!("failed to run default terminal setup: {err}"))?
}

/// Check whether the system clipboard currently contains an image (e.g. screenshot / copied PNG).
///
/// Used so `Ctrl+V` / Paste forwards raw `Ctrl+V` (`\x16`) to terminal apps like `agy` and `claude`
/// when the clipboard contains an image instead of plain text.
///
/// Frontend invoke: `invoke("clipboard_has_image")`.
#[tauri::command]
async fn clipboard_has_image(app: AppHandle) -> bool {
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_clipboard_manager::ClipboardExt;
        app.clipboard().read_image().is_ok()
    })
    .await
    .unwrap_or(false)
}

/// Entrypoint for the Tauri v2 desktop host application.
pub fn run() {
    let app_display_name = resolve_app_display_name();
    let log_tag = app_display_name.to_ascii_lowercase();
    termon_core::logging::init_file_logging(&log_tag);

    let cli_args: Vec<String> = std::env::args().collect();
    let mut launch = parse_launch_options(&cli_args);

    if launch.set_default_and_exit {
        match apply_set_as_default_terminal() {
            Ok(status) => {
                println!("{}: {}", status.summary, status.detail);
                return;
            }
            Err(err) => {
                eprintln!("Failed to set Termon as default terminal: {err}");
                std::process::exit(1);
            }
        }
    }

    if launch.cwd.is_none() {
        if let Ok(cwd) = std::env::current_dir() {
            launch.cwd = Some(cwd.to_string_lossy().to_string());
        }
    }

    let ui_ipc_endpoint = resolve_ui_ipc_endpoint();
    if try_forward_to_existing_instance(&ui_ipc_endpoint, &launch) {
        return;
    }

    let listener_endpoint = ui_ipc_endpoint.clone();
    tauri::Builder::default()
        .plugin(tauri_plugin_clipboard_manager::init())
        .manage(AppState::with_launch_options(launch))
        .setup(move |app| {
            let app_handle = app.handle().clone();
            if app_display_name != "Termon" {
                if let Some(main_win) = app.get_webview_window("main") {
                    let _ = main_win.set_title(&app_display_name);
                }
            }
            let bridge = Arc::clone(&app.state::<AppState>().bridge);
            let daemon_app = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = bridge.ensure_connected(app_event_sink(daemon_app)).await {
                    tracing::warn!(error = %err, "initial connection to termond failed");
                }
            });
            spawn_single_instance_listener(app_handle, listener_endpoint);
            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Focused(true) => {
                let label = window.label().to_string();
                let state = window.state::<AppState>();
                if let Ok(mut focused) = state.last_focused_window.lock() {
                    *focused = Some(label.clone());
                };
                if let Ok(mut mru) = state.window_mru.lock() {
                    mru.retain(|item| item != &label);
                    mru.insert(0, label);
                };
            }
            tauri::WindowEvent::Destroyed => {
                let label = window.label();
                let state = window.state::<AppState>();
                if let Ok(mut registry) = state.session_registry.lock() {
                    registry.unregister_window(label);
                }
                let _ = state
                    .window_modes
                    .lock()
                    .map(|mut modes| modes.remove(label));
                let _ = state
                    .window_order
                    .lock()
                    .map(|mut order| order.retain(|item| item != label));
                let _ = state
                    .window_mru
                    .lock()
                    .map(|mut mru| mru.retain(|item| item != label));
                let _ = state
                    .closing_windows
                    .lock()
                    .map(|mut closing| closing.remove(label));
                let _ = state
                    .window_tab_titles
                    .lock()
                    .map(|mut titles| titles.remove(label));
                let _ = state
                    .launch_options
                    .lock()
                    .map(|mut launches| launches.remove(label));
                if let Ok(mut focused) = state.last_focused_window.lock() {
                    if focused.as_deref() == Some(label) {
                        *focused = None;
                    }
                };
                if let Ok(mut preview) = state.active_drop_preview_window.lock() {
                    if preview.as_deref() == Some(label) {
                        *preview = None;
                    }
                };
            }
            tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
                let path_strings: Vec<String> = paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !path_strings.is_empty() {
                    let label = window.label().to_string();
                    let payload = FilesDroppedEvent {
                        target_window: label.clone(),
                        paths: path_strings,
                    };
                    if let Err(err) =
                        window
                            .app_handle()
                            .emit_to(&label, EVENT_FILES_DROPPED, payload)
                    {
                        tracing::debug!(error = %err, "failed to emit files-dropped event");
                    }
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            daemon_request,
            pty_write,
            open_new_window,
            close_window_if_others_exist,
            list_windows,
            move_session_to_window,
            detach_session_to_new_window,
            merge_all_windows,
            update_tab_drag_hover,
            clear_tab_drag_hover,
            complete_cross_window_tab_drag,
            open_folder_in_file_manager,
            open_external_url,
            open_config_file,
            register_window_sessions,
            focus_window_with_session,
            get_window_mode,
            get_launch_options,
            get_default_terminal_status,
            set_as_default_terminal,
            clipboard_has_image,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Termon desktop application");

    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(&ui_ipc_endpoint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termon_core::protocol::encode_daemon_message;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "termon-app-test-{prefix}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn parse_window_mode_from_query_detects_incognito_variants() {
        assert_eq!(
            parse_window_mode_from_query("incognito-1", "?incognito=1"),
            WindowMode {
                label: "incognito-1".to_string(),
                incognito: true,
            }
        );
        assert!(parse_window_mode_from_query("w", "incognito=1").incognito);
        assert!(parse_window_mode_from_query("w", "?foo=bar&incognito=true#hash").incognito);
        assert!(
            parse_window_mode_from_query("w", "http://localhost:5173/index.html?incognito=1")
                .incognito
        );
        assert!(!parse_window_mode_from_query("main", "").incognito);
        assert!(!parse_window_mode_from_query("main", "index.html").incognito);
        assert!(!parse_window_mode_from_query("main", "?incognito=0").incognito);
        assert!(!parse_window_mode_from_query("main", "?incognito=false").incognito);
        assert!(!parse_window_mode_from_query("main", "?other=1").incognito);
    }

    #[test]
    fn resolve_termond_binary_path_prefers_sibling_then_deps_parent_then_path() {
        let root = make_temp_dir("resolve-bin");
        let bin_name = termond_binary_name();

        let exe_dir = root.join("bin");
        let path_dir_a = root.join("path_a");
        let path_dir_b = root.join("path_b");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&path_dir_a).unwrap();
        std::fs::create_dir_all(&path_dir_b).unwrap();

        let fake_exe = exe_dir.join("termon");
        let sibling_daemon = exe_dir.join(bin_name);
        let path_daemon = path_dir_b.join(bin_name);
        std::fs::write(&fake_exe, b"").unwrap();
        std::fs::write(&path_daemon, b"").unwrap();

        let joined_path = std::env::join_paths([&path_dir_a, &path_dir_b]).unwrap();

        // 1. No sibling yet -> resolves from PATH (second directory).
        let found = resolve_termond_binary_path(Some(&fake_exe), Some(joined_path.as_os_str()));
        assert_eq!(found.as_deref(), Some(path_daemon.as_path()));

        // 2. Sibling exists -> takes precedence over PATH.
        std::fs::write(&sibling_daemon, b"").unwrap();
        let found = resolve_termond_binary_path(Some(&fake_exe), Some(joined_path.as_os_str()));
        assert_eq!(found.as_deref(), Some(sibling_daemon.as_path()));

        // 3. Running from target/debug/deps/test-bin -> resolves parent target/debug/termond.
        let deps_dir = exe_dir.join("deps");
        std::fs::create_dir_all(&deps_dir).unwrap();
        let deps_exe = deps_dir.join("termon_app-test");
        std::fs::write(&deps_exe, b"").unwrap();
        let found = resolve_termond_binary_path(Some(&deps_exe), None);
        assert_eq!(found.as_deref(), Some(sibling_daemon.as_path()));

        // 4. Absent from both -> returns None.
        let empty_exe = path_dir_a.join("termon");
        let only_empty_path = std::env::join_paths([&path_dir_a]).unwrap();
        assert_eq!(
            resolve_termond_binary_path(Some(&empty_exe), Some(only_empty_path.as_os_str())),
            None
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_window_registry_tracks_updates_transfers_and_unregistration() {
        let mut registry = SessionWindowRegistry::new();

        registry.register_window_sessions(
            "main",
            vec![
                "sess-1".to_string(),
                "sess-2".to_string(),
                "sess-1".to_string(),
            ],
        );
        assert_eq!(registry.window_for_session("sess-1"), Some("main"));
        assert_eq!(registry.window_for_session("sess-2"), Some("main"));
        assert_eq!(
            registry.sessions_for_window("main"),
            &["sess-1".to_string(), "sess-2".to_string()]
        );

        // Transfer sess-2 to window-2 and add sess-3.
        registry
            .register_window_sessions("window-2", vec!["sess-2".to_string(), "sess-3".to_string()]);
        assert_eq!(registry.window_for_session("sess-2"), Some("window-2"));
        assert_eq!(registry.window_for_session("sess-3"), Some("window-2"));
        assert_eq!(
            registry.sessions_for_window("main"),
            &["sess-1".to_string()]
        );

        // Updating main replaces previous sessions.
        registry.register_window_sessions("main", vec!["sess-4".to_string()]);
        assert_eq!(registry.window_for_session("sess-1"), None);
        assert_eq!(registry.window_for_session("sess-4"), Some("main"));

        // Unregistering window-2 removes its sessions without affecting main.
        let removed = registry.unregister_window("window-2");
        assert_eq!(removed, vec!["sess-2".to_string(), "sess-3".to_string()]);
        assert_eq!(registry.window_for_session("sess-2"), None);
        assert_eq!(registry.window_for_session("sess-3"), None);
        assert_eq!(registry.window_for_session("sess-4"), Some("main"));
    }

    #[test]
    fn ensure_config_file_exists_creates_defaults_without_overwriting_existing() {
        let root = make_temp_dir("config");
        let cfg_path = root.join("nested").join("config.toml");
        assert!(!cfg_path.exists());

        ensure_config_file_exists(&cfg_path).expect("create default config");
        assert!(cfg_path.is_file());
        let loaded = termon_core::config::load_config(&cfg_path).expect("load created config");
        assert_eq!(loaded, Config::default());

        // Overwrite with custom comment and verify ensure_config_file_exists does not clobber it.
        std::fs::write(&cfg_path, "# custom user config\nretention_days = 30\n").unwrap();
        ensure_config_file_exists(&cfg_path).expect("keep existing config");
        let raw = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(raw.contains("# custom user config"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn daemon_connection_multiplexes_rpc_events_and_pty_frames() {
        let root = make_temp_dir("ipc-mux");
        #[cfg(unix)]
        let endpoint = root.join("mock.sock").to_string_lossy().into_owned();
        #[cfg(windows)]
        let endpoint = format!(
            "termon-app-test-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::SeqCst)
        );

        let name = to_local_socket_name(&endpoint).expect("socket name");
        let listener = ListenerOptions::new()
            .name(name)
            .create_tokio()
            .expect("bind mock daemon listener");

        let server_task = tokio::spawn(async move {
            let stream = listener.accept().await.expect("accept client");
            let stream = Arc::new(stream);
            let mut reader = &*stream;
            let mut writer = &*stream;
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];

            let mut got_rpc = false;
            let mut got_pty = false;

            while !(got_rpc && got_pty) {
                let n = reader.read(&mut chunk).await.expect("read frame");
                assert!(n > 0);
                buf.extend_from_slice(&chunk[..n]);

                while let Some((frame, consumed)) = try_decode_frame(&buf).expect("decode frame") {
                    buf.drain(..consumed);
                    match frame {
                        Frame::Control(_) => {
                            let msg = frame.decode_client_message().expect("decode client msg");
                            assert_eq!(msg.request, ClientRequest::GetConfig);
                            let ev_wire = encode_daemon_message(&DaemonMessage::Event(
                                DaemonEvent::PaneTitleChanged {
                                    session_id: "s-1".to_string(),
                                    pane_id: "p-1".to_string(),
                                    title: "zsh".to_string(),
                                },
                            ))
                            .unwrap();
                            writer.write_all(&ev_wire).await.unwrap();

                            let resp_wire = encode_daemon_message(&DaemonMessage::Response {
                                request_id: msg.request_id,
                                result: DaemonResponse::Config {
                                    config: Config::default(),
                                },
                            })
                            .unwrap();
                            writer.write_all(&resp_wire).await.unwrap();
                            got_rpc = true;
                        }
                        Frame::PtyData { pane_id, data } => {
                            assert_eq!(pane_id, "p-1");
                            assert_eq!(data, b"echo hi\n");
                            let echo_wire = encode_frame(&Frame::PtyData {
                                pane_id,
                                data: b"hi\r\n".to_vec(),
                            })
                            .unwrap();
                            writer.write_all(&echo_wire).await.unwrap();
                            got_pty = true;
                        }
                    }
                }
            }
        });

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });

        let stream = connect_ipc(&endpoint)
            .await
            .expect("connect to mock daemon");
        let conn = DaemonConnection::from_stream(stream, sink);

        let resp = conn
            .request(ClientRequest::GetConfig)
            .await
            .expect("RPC response");
        assert_eq!(
            resp,
            DaemonResponse::Config {
                config: Config::default()
            }
        );

        conn.write_pty("p-1".to_string(), b"echo hi\n".to_vec())
            .await
            .expect("write PTY");

        let mut received_daemon_event = false;
        let mut received_pty_data = false;
        let deadline = tokio::time::sleep(Duration::from_secs(2));
        tokio::pin!(deadline);

        while !(received_daemon_event && received_pty_data) {
            tokio::select! {
                maybe_ev = ev_rx.recv() => {
                    match maybe_ev.expect("event channel open") {
                        BridgeEvent::DaemonEvent(ev)
                            if matches!(*ev, DaemonEvent::PaneTitleChanged { ref title, .. } if title == "zsh") =>
                        {
                            received_daemon_event = true;
                        }
                        BridgeEvent::PtyData(PtyDataEvent { pane_id, data_b64 }) => {
                            assert_eq!(pane_id, "p-1");
                            let decoded = base64::engine::general_purpose::STANDARD
                                .decode(&data_b64)
                                .expect("valid base64");
                            assert_eq!(decoded, b"hi\r\n");
                            received_pty_data = true;
                        }
                        other => panic!("unexpected event: {other:?}"),
                    }
                }
                _ = &mut deadline => panic!("timed out waiting for bridged events"),
            }
        }

        server_task.await.expect("mock server exited cleanly");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_folder_path_accepts_directory_and_rejects_regular_file_or_missing() {
        let root = make_temp_dir("validate-folder");
        let file_path = root.join("untrusted-script.sh");
        std::fs::write(&file_path, b"#!/bin/sh\necho nope\n").unwrap();

        let dir_str = format!("  {}  ", root.display());
        assert_eq!(
            validate_folder_path(&dir_str).expect("existing directory should be accepted"),
            root
        );

        let file_err = validate_folder_path(&file_path.to_string_lossy())
            .expect_err("regular file must be rejected");
        assert!(
            file_err.contains("not a directory"),
            "unexpected error: {file_err}"
        );

        let missing_err = validate_folder_path(&root.join("missing").to_string_lossy())
            .expect_err("missing path must be rejected");
        assert!(
            missing_err.contains("does not exist"),
            "unexpected error: {missing_err}"
        );

        let empty_err = validate_folder_path("   ").expect_err("empty path must be rejected");
        assert!(
            empty_err.contains("must not be empty"),
            "unexpected error: {empty_err}"
        );

        let app_bundle = root.join("Evil.app");
        std::fs::create_dir_all(&app_bundle).unwrap();
        assert!(is_macos_bundle_dir(&app_bundle));
        let app_err = validate_folder_path(&app_bundle.to_string_lossy())
            .expect_err(".app bundle directory must be rejected");
        assert!(
            app_err.contains("bundle directory"),
            "unexpected error: {app_err}"
        );

        let upper_workflow = root.join("RunMe.WORKFLOW");
        std::fs::create_dir_all(&upper_workflow).unwrap();
        assert!(is_macos_bundle_dir(&upper_workflow));
        validate_folder_path(&upper_workflow.to_string_lossy())
            .expect_err(".WORKFLOW bundle directory must be rejected");

        let plist_bundle = root.join("DisguisedDir");
        std::fs::create_dir_all(plist_bundle.join("Contents")).unwrap();
        std::fs::write(
            plist_bundle.join("Contents").join("Info.plist"),
            b"<plist/>",
        )
        .unwrap();
        assert!(is_macos_bundle_dir(&plist_bundle));
        validate_folder_path(&plist_bundle.to_string_lossy())
            .expect_err("directory containing Contents/Info.plist must be rejected");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn daemon_connection_unblocks_pending_requests_promptly_on_disconnect() {
        let root = make_temp_dir("ipc-disconnect");
        #[cfg(unix)]
        let endpoint = root.join("drop.sock").to_string_lossy().into_owned();
        #[cfg(windows)]
        let endpoint = format!(
            "termon-app-drop-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::SeqCst)
        );

        let name = to_local_socket_name(&endpoint).expect("socket name");
        let listener = ListenerOptions::new()
            .name(name)
            .create_tokio()
            .expect("bind mock listener");

        let server_task = tokio::spawn(async move {
            let stream = listener.accept().await.expect("accept client");
            let mut reader = &stream;
            let mut chunk = [0u8; 1024];
            let _ = reader.read(&mut chunk).await;
            // Drop without sending any response to simulate sudden daemon disconnect.
        });

        let sink: EventSink = Arc::new(|_| {});
        let stream = connect_ipc(&endpoint).await.expect("connect to mock");
        let conn = DaemonConnection::from_stream(stream, sink);

        let started = Instant::now();
        let err = conn
            .request(ClientRequest::GetConfig)
            .await
            .expect_err("in-flight RPC must fail when peer disconnects");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "pending request hung too long: {:?}",
            started.elapsed()
        );
        assert!(err.contains("closed"), "unexpected error: {err}");

        server_task.await.expect("mock server exited");

        // Subsequent request after disconnect must also fail immediately via the locked alive check.
        let started = Instant::now();
        let err2 = conn
            .request(ClientRequest::GetConfig)
            .await
            .expect_err("post-disconnect RPC must fail immediately");
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "post-disconnect request hung too long: {:?}",
            started.elapsed()
        );
        assert!(err2.contains("closed"), "unexpected error: {err2}");
        assert!(!conn.is_alive());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_launch_options_handles_default_terminal_flags() {
        let args: Vec<String> = vec![
            "termon",
            "--working-directory",
            "/tmp/my project",
            "--incognito",
            "-e",
            "htop",
            "--sort-key",
            "PERCENT_CPU",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let opts = parse_launch_options(&args);
        assert_eq!(opts.cwd.as_deref(), Some("/tmp/my project"));
        assert!(opts.incognito);
        assert_eq!(opts.command.as_deref(), Some("htop --sort-key PERCENT_CPU"));
        assert!(!opts.set_default_and_exit);

        let args2: Vec<String> = vec!["termon", "--cwd=/var/log", "--set-default"]
            .into_iter()
            .map(String::from)
            .collect();
        let opts2 = parse_launch_options(&args2);
        assert_eq!(opts2.cwd.as_deref(), Some("/var/log"));
        assert!(opts2.set_default_and_exit);
    }

    #[test]
    fn upsert_xdg_terminals_and_xfce_helpers_preserve_entries() {
        let xdg = upsert_xdg_terminals_list(
            "konsole.desktop\ntermon.desktop\norg.gnome.Terminal.desktop\n",
            "termon.desktop",
        );
        assert_eq!(
            xdg,
            "termon.desktop\nkonsole.desktop\norg.gnome.Terminal.desktop\n"
        );

        let xfce =
            upsert_xfce_helpers_rc("WebBrowser=firefox\nTerminalEmulator=konsole\n", "termon");
        assert_eq!(xfce, "WebBrowser=firefox\nTerminalEmulator=termon\n");

        let xfce_new = upsert_xfce_helpers_rc("WebBrowser=firefox\n", "termon");
        assert_eq!(xfce_new, "WebBrowser=firefox\nTerminalEmulator=termon\n");
    }

    #[test]
    fn parse_run_file_and_dolphin_service_menus_handle_scripts_and_spaces() {
        let args: Vec<String> = vec!["termon", "--run-file", "/tmp/my dir/hello.py"]
            .into_iter()
            .map(String::from)
            .collect();
        let opts = parse_launch_options(&args);
        assert_eq!(opts.cwd.as_deref(), Some("/tmp/my dir"));
        assert_eq!(
            opts.command.as_deref(),
            Some("python3 '/tmp/my dir/hello.py'")
        );
        assert!(opts.explicit_launch);

        let open_desktop = render_dolphin_open_here_desktop("termon");
        assert!(open_desktop.contains("Name=Open in Termon"));
        assert!(open_desktop.contains("Icon="));
        assert!(open_desktop.contains("X-KDE-Priority=TopLevel"));
        assert!(open_desktop.contains("Exec=termon --working-directory %f"));

        let run_desktop = render_dolphin_run_in_desktop("termon");
        assert!(run_desktop.contains("Name=Run in Termon"));
        assert!(run_desktop.contains("Icon="));
        assert!(run_desktop.contains("text/x-python"));
        assert!(run_desktop.contains("application/x-executable"));
        assert!(run_desktop.contains("Exec=termon --run-file %f"));
    }

    #[test]
    fn parse_launch_options_supports_new_window_flag() {
        let args: Vec<String> = vec!["termon", "--new-window", "--cwd", "/tmp/work"]
            .into_iter()
            .map(String::from)
            .collect();
        let opts = parse_launch_options(&args);
        assert!(opts.new_window);
        assert_eq!(opts.cwd.as_deref(), Some("/tmp/work"));

        let args_short: Vec<String> = vec!["termon", "-w"].into_iter().map(String::from).collect();
        assert!(parse_launch_options(&args_short).new_window);
    }

    #[test]
    fn external_launch_routing_opens_new_window_in_home_and_tab_in_project_dir() {
        let root = make_temp_dir("external-routing");
        let fake_home = root.join("home");
        let project_dir = fake_home.join("projects").join("termon");
        std::fs::create_dir_all(&project_dir).unwrap();

        // Ctrl+Alt+T / plain launch inside home directory -> independent new window
        let home_launch = LaunchOptions {
            cwd: Some(fake_home.to_string_lossy().into_owned()),
            ..Default::default()
        };
        assert!(should_open_new_window_on_external_launch(
            &home_launch,
            Some(&fake_home)
        ));

        // Open in Termon in a non-home project folder -> attach as tab in existing window
        let project_launch = LaunchOptions {
            cwd: Some(project_dir.to_string_lossy().into_owned()),
            explicit_launch: true,
            ..Default::default()
        };
        assert!(!should_open_new_window_on_external_launch(
            &project_launch,
            Some(&fake_home)
        ));

        // Explicit --new-window in project folder -> independent new window
        let forced_new = LaunchOptions {
            cwd: Some(project_dir.to_string_lossy().into_owned()),
            new_window: true,
            ..Default::default()
        };
        assert!(should_open_new_window_on_external_launch(
            &forced_new,
            Some(&fake_home)
        ));

        // --incognito -> independent incognito window
        let incognito_launch = LaunchOptions {
            cwd: Some(project_dir.to_string_lossy().into_owned()),
            incognito: true,
            ..Default::default()
        };
        assert!(should_open_new_window_on_external_launch(
            &incognito_launch,
            Some(&fake_home)
        ));

        // --run-file / -e command in home folder -> attach as tab in existing window
        let run_cmd_launch = LaunchOptions {
            cwd: Some(fake_home.to_string_lossy().into_owned()),
            command: Some("python3 script.py".to_string()),
            explicit_launch: true,
            ..Default::default()
        };
        assert!(!should_open_new_window_on_external_launch(
            &run_cmd_launch,
            Some(&fake_home)
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn format_window_display_title_formats_single_multi_and_incognito() {
        assert_eq!(format_window_display_title(1, &[], false), "Window 1");
        assert_eq!(
            format_window_display_title(1, &["TerManager".to_string()], false),
            "Window 1 — TerManager"
        );
        assert_eq!(
            format_window_display_title(
                2,
                &[
                    "TerManager".to_string(),
                    "kali".to_string(),
                    "tmp".to_string()
                ],
                false
            ),
            "Window 2 — TerManager (+2)"
        );
        assert_eq!(
            format_window_display_title(1, &["kali".to_string()], true),
            "Anonymous Window 1 — kali"
        );
    }

    #[test]
    fn single_instance_socket_forwards_launch_options_roundtrip() {
        let root = make_temp_dir("single-instance");
        #[cfg(unix)]
        let endpoint = root.join("ui.sock").to_string_lossy().into_owned();
        #[cfg(windows)]
        let endpoint = format!(
            "termon-ui-test-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::SeqCst)
        );

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let ep_server = endpoint.clone();
        let (received_tx, received_rx) = std::sync::mpsc::channel::<LaunchOptions>();
        let server_handle = rt.spawn(async move {
            let listener = bind_ui_single_instance_listener(&ep_server)
                .await
                .expect("bind ui listener");
            let stream = listener.accept().await.expect("accept client");
            let mut reader = &stream;
            let mut buf = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                let n = reader.read(&mut chunk).await.expect("read");
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.contains(&b'\n') {
                    break;
                }
            }
            let line = buf.split(|&b| b == b'\n').next().unwrap_or(&[]);
            let parsed: LaunchOptions = serde_json::from_slice(line).expect("decode launch");
            let _ = received_tx.send(parsed);
            let mut writer = &stream;
            writer.write_all(b"OK\n").await.expect("write ack");
            writer.flush().await.expect("flush ack");
        });

        std::thread::sleep(Duration::from_millis(40));

        let payload = LaunchOptions {
            cwd: Some("/tmp/demo-project".to_string()),
            command: None,
            incognito: false,
            new_window: false,
            explicit_launch: true,
            adopt_session_ids: vec![],
            set_default_and_exit: false,
        };
        assert!(try_forward_to_existing_instance(&endpoint, &payload));
        let got = received_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("server received launch");
        assert_eq!(got.cwd.as_deref(), Some("/tmp/demo-project"));
        assert!(got.explicit_launch);

        rt.block_on(server_handle).expect("server task finished");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn point_in_window_tab_drop_zone_matches_titlebar_and_tabbar_band() {
        let rect = WindowDropRect {
            outer_x: 100.0,
            outer_y: 80.0,
            outer_width: 1200.0,
            outer_height: 780.0,
            inner_y: 112.0,
            scale_factor: 1.0,
        };

        // Inside titlebar / tab bar band -> true
        assert!(point_in_window_tab_drop_zone(400.0, 95.0, &rect));
        assert!(point_in_window_tab_drop_zone(400.0, 140.0, &rect));
        assert!(point_in_window_tab_drop_zone(400.0, 210.0, &rect));

        // Slightly above top border (within 12px tolerance) -> true
        assert!(point_in_window_tab_drop_zone(400.0, 72.0, &rect));

        // Deep inside terminal viewport below tab strip -> false
        assert!(!point_in_window_tab_drop_zone(400.0, 350.0, &rect));
        // Outside left/right horizontal bounds -> false
        assert!(!point_in_window_tab_drop_zone(50.0, 130.0, &rect));
        assert!(!point_in_window_tab_drop_zone(1350.0, 130.0, &rect));
    }

    #[test]
    fn launch_options_rejects_control_characters_in_run_file_and_exec() {
        let evil_run = vec![
            "termon".to_string(),
            "--run-file".to_string(),
            "/tmp/safe.py\nrm -rf /".to_string(),
        ];
        let opts = parse_launch_options(&evil_run);
        assert_eq!(opts.command, None);
        assert!(try_build_run_file_command(Path::new("/tmp/a\nb.sh")).is_err());

        let evil_exec = vec![
            "termon".to_string(),
            "-e".to_string(),
            "echo ok\r\nid".to_string(),
        ];
        assert_eq!(parse_launch_options(&evil_exec).command, None);

        // quote_posix_arg strips newlines even if invoked directly
        assert!(!quote_posix_arg("foo\nbar").contains('\n'));
    }

    #[test]
    fn validate_external_url_allows_only_http_and_https() {
        assert_eq!(
            validate_external_url("https://example.com/docs?q=1").unwrap(),
            "https://example.com/docs?q=1"
        );
        assert_eq!(
            validate_external_url("http://127.0.0.1:5173/app").unwrap(),
            "http://127.0.0.1:5173/app"
        );
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("ssh://user@host").is_err());
        assert!(validate_external_url("https://example.com/\nid").is_err());
        assert!(validate_external_url("https://").is_err());
        assert!(validate_external_url("   ").is_err());
    }

    #[test]
    fn should_close_empty_window_closes_extra_windows_but_keeps_last_remaining_window() {
        let mut closing = HashSet::new();

        // Only 1 window open -> must stay open.
        let one: HashSet<String> = ["main".to_string()].into_iter().collect();
        assert!(!should_close_empty_window("main", &one, &mut closing));

        // 2 windows open -> first emptied window closes, second concurrent call stays open.
        let two: HashSet<String> = ["main".to_string(), "window-1".to_string()]
            .into_iter()
            .collect();
        assert!(should_close_empty_window("window-1", &two, &mut closing));
        assert!(!should_close_empty_window("window-1", &two, &mut closing));
        assert!(
            !should_close_empty_window("main", &two, &mut closing),
            "remaining window must stay open even before the closing window finishes destroying"
        );
    }
}
