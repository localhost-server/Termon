# Termon

[![CI](https://github.com/localhost-server/Termon/actions/workflows/ci.yml/badge.svg)](https://github.com/localhost-server/Termon/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3%20%2B%20Commercial-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%7C%20macOS%20%7C%20Windows-informational.svg)](#cross-platform-notes)
[![Privacy](https://img.shields.io/badge/Telemetry-Zero%20%2F%20100%25%20Offline-brightgreen.svg)](#features)
[![Stack](https://img.shields.io/badge/Built%20With-Rust%20%2B%20Tauri%20v2%20%2B%20WebGL-6366f1.svg)](#architecture--code-structure)

**Termon** is a fast, **100% offline**, browser-style cross-platform desktop terminal for **Linux, macOS, and Windows** built with **Rust**, **Tauri v2**, **React**, and **WebGL xterm.js**.

Traditional terminals like **Konsole** or **GNOME Terminal** destroy running processes the instant you misclick `×`, forget your split-pane layout and working directories after a crash, and make it painful to find what you ran two days ago. **Termon** pairs a persistent native Rust PTY daemon (`termond`) with browser-style tab/window management and SQLite FTS5 session history — so your workflow never gets lost.

<p align="center">
  <img src="docs/media/termon-demo-1440p.gif" alt="Termon 1440p interactive workflow walkthrough: multi-tab splits, live Command Log, Session & Split Lineage History, Theme Studio, Anonymous Mode, and About" width="100%" />
</p>

---

## Why Termon vs. Konsole & Other Terminals?

| Capability | **Termon** | Konsole / GNOME Terminal | Alacritty / Kitty | Warp |
| --- | :---: | :---: | :---: | :---: |
| **Live Undo Grace (`Ctrl+Shift+T`)** — rescues accidentally closed tabs with running processes (`msfconsole`, `ssh`, builds) alive | **Yes (Live Reattach)** | No (kills process) | No | No |
| **Searchable Session, Command, Folder & Output History (`Ctrl+H`)** backed by local SQLite FTS5 | **Yes (Full-Text)** | Scrollback only | Scrollback only | Cloud-tied |
| **Exact Split-Pane Lineage & `Reopen Split`** — restores closed splits directly inside their original tab & folder | **Yes** | No | No | No |
| **Browser-Style Cross-Window Tab Drag** — drag a live tab out to a new window or into another window with zero shell restart | **Yes (Live PTY)** | Partial / Limited | No | Partial |
| **30s Scrollback Checkpoints & Crash Recovery** — restores tabs, folders & scrollback after crashes | **Yes** | No | No | Partial |
| **Zero-Trace Anonymous Mode (`Ctrl+Shift+N`)** — disables Termon SQLite, Undo Grace & shell history (`HISTFILE=/dev/null`, `fish_private_mode=1`); closing immediately ends the tab | **Yes** | No | No | No |
| **Smart Session Resume** — 1-click multi-instance resume for AI CLIs (`agy`, `claude`, `codex`, `gemini`, `opencode`, `aider`, `goose`) + local `docker`/`podman`/`tmux`/`screen`/`wsl` | **Yes** | No | No | Proprietary AI |
| **100% Offline, No Login, Zero Telemetry** | **Yes (~7 MB `.deb`)** | Yes | Yes | No (Account required) |

---

## 1440p Screenshots

### Multi-Tab Recursive Splits + Live Command Log Sidebar (`Ctrl+Shift+L`)
Split vertically or horizontally to any depth, jump straight to any command's scrollback line, inspect exit codes & execution durations, and `Ctrl+Click` URLs straight from terminal output.

![Termon Workspace and Command Log Sidebar (1440p)](docs/media/termon-workspace-1440p.png)

### Session History Explorer & Pane Time-Flow Lineage (`Ctrl+H`)
Search commands, folders, and captured output across every session in milliseconds. See live `Open`, `Closing` (Undo Grace), and `Closed` states, inspect every split pane's lineage, and click **Reopen Split** or **Reopen in this folder**.

![Termon Session History and Pane Time-Flow Lineage (1440p)](docs/media/termon-history-lineage-1440p.png)

### Theme Studio & Live Preview (`Ctrl+,`)
Switch instantly across 12 curated dark, medium, and light themes — including **Termon Obsidian**, **BroCU Pitch Black (AMOLED)**, **Dracula**, **Tokyo Night**, **Gruvbox Dark**, **Nord**, **Monokai**, **Soft Slate**, **Dusk Sage**, **Clean Daylight**, and **Warm Paper** — plus live font size and real OS window opacity controls.

![Termon Theme Studio (1440p)](docs/media/termon-themes-1440p.png)

### Zero-Trace Anonymous Window (`Ctrl+Shift+N`)
Isolated violet-accented windows with a right-aligned **Anonymous** badge: zero SQLite writes, zero scrollback checkpoints, zero Undo Grace (closing an Anonymous tab/window immediately closes the session and stops processes inside it — `Ctrl+Shift+T` is disabled), `HISTFILE=/dev/null`, and `fish_private_mode=1`. On close, Termon also cleans up linked anonymous `agy`/`claude` local chat records created during that tab *(note: other third-party tools like `codex`, `gemini`, `aider`, or running `docker` containers still manage their own external state independently)*. Pressing `Ctrl+N` still opens a normal tracked window while `Ctrl+Shift+N` opens another Anonymous window.

![Termon Anonymous Window (1440p)](docs/media/termon-anonymous-1440p.png)

---

## Quick Install

### Debian / Ubuntu / Kali Linux (`.deb`)

Download the latest `.deb` package from **[GitHub Releases](https://github.com/localhost-server/Termon/releases/latest)**:

```bash
sudo apt install -y ./termon_0.1.0_amd64.deb

# Optional: register Termon as your desktop default terminal + Dolphin/Nautilus context menus
termon --set-default
```

### Windows (`setup.exe` Installer or Portable `.zip`)

Download **`Termon-0.1.0-windows-x86_64-setup.exe`** from the [GitHub Releases](https://github.com/localhost-server/Termon/releases) page and run the standard Windows setup wizard (includes Start Menu/Desktop shortcuts, `PATH` setup, Windows Explorer **Open in Termon** right-click menu, and Add/Remove Programs uninstaller). A portable **`termon-0.1.0-windows-x86_64.zip`** is also available on the same release page.

### macOS (Apple Silicon `.dmg`)

Download **`termon-0.1.0-macos-arm64.dmg`** from [GitHub Releases](https://github.com/localhost-server/Termon/releases) and drag `Termon.app` into `/Applications`.

---

## Features

- **Background PTY Daemon (`termond`):** Keeps live shells decoupled from desktop windows over Unix domain sockets / Windows named pipes (`0600` private permissions) with binary PTY framing, bounded scrollback buffers, and SQLite (WAL + FTS5) persistence.
- **Browser-Style Tabs & Multi-Window Transfer (Zero Shell Restart):**
  - Reorder any tab freely (terminal sessions, `⏱ History`, and `⚙ Settings`).
  - **Drag a tab out** vertically to detach its live shell into a new window without restarting it.
  - **Drag a tab onto another Termon window's tab bar** to merge it straight back (automatically closing the emptied window).
  - **Browser-style empty-window closing:** Closing the last tab in a secondary window closes that window automatically, while the last remaining window stays open with a quick `+ New Tab` prompt.
  - **Right-click any terminal tab** for **Move Tab to New Window**, **Move Tab to Window → Window N**, **Merge All Windows**, and **Close Tab**.
  - **Smart external launches:** Launching Termon via `Ctrl+Alt+T` in your home folder opens an independent window; opening Termon from a specific project folder (`Open in Termon`) or script (`Run in Termon`) attaches as a new tab in your existing Termon window.
- **Recursive Split Panes:** Split vertically or horizontally to any depth, drag dividers to resize, double-click a divider to reset 50/50, navigate panes directionally, and zoom/unzoom individual panes.
- **Browser-Grade Session Recovery:**
  - **Live Undo Grace Window:** Closing a pane with an active foreground process keeps it alive during the configurable grace period (`Closed "<cmd>" — [Undo] [Kill Now]`) so accidental closes reattach live with full scrollback intact.
  - **Window Batch Undo (`Ctrl+Shift+T`):** Closing a window with multiple tabs saves them as a group and restores all of them together.
  - **Crash Recovery & Smart Resume:** Periodic 30-second zlib-compressed scrollback checkpoints let Termon offer `[Restore Previous Sessions (N)]` after an unexpected exit, plus independent multi-instance Smart Resume suggestions for AI CLIs (`agy`, `claude`, `codex`, `gemini`, `opencode`, `aider`, `goose`, `kiro-cli`, plus custom rules) and local containers/multiplexers (`docker`, `podman`, `wsl`, `screen -d -R`, `tmux new -A`).
- **Smooth Inertial Scrolling & Editor-Style Word Editing:** Silky fractional-row wheel momentum with a smart cursor-move cushion brake (toggleable in *Settings → General & Shell*, automatically passes straight through in `vim`, `htop`, and AI TUIs), plus `Ctrl+Backspace` / `Ctrl+Delete` word deletion and `Ctrl+V` clipboard screenshot paste.
- **Live Session History Explorer (`Ctrl+H`):** Search sessions, commands, outputs, and folder trails across all open windows in real time; filter by `Open` / `Closed` / `Failed` / Date; inspect full pane time-flow lineage; reopen exact closed splits or jump straight to active tabs.
- **Command Log Sidebar (`Ctrl+Shift+L`):** Live chronological command log for the active pane with exit status badges, durations, folder breadcrumbs, expandable captured output, and click-to-jump scrollback.
- **Anonymous / Incognito Windows (`Ctrl+Shift+N`):** Isolated dark-violet windows that persist zero Termon SQLite history, zero scrollback, and zero Undo Grace (closing immediately ends the session and hides History & Recently Closed UI), plus automatic cleanup of linked anonymous `agy`/`claude` chats on close (external third-party CLIs/containers keep their own external state).
- **Unified Settings & Theme Studio (`Ctrl+,`):** 12 built-in dark, medium, and light palettes, custom color pickers, live terminal preview, font size (`10px–28px`), real OS desktop window opacity (`0%–100%`), default shell & startup settings, 1-click **Set as Default Terminal**, **Shortcuts** reference, and **About** section.
- **Hardened Local Security:** Strict Tauri CSP, minimal JS capabilities, per-pane `TERMON_NONCE`-authenticated `OSC 633;E` shell integration, local-hostname-checked `OSC 7`, strict `http://`/`https://` `Ctrl+Click` link opener, and `0600` rotating debug logs (`~/.local/state/termon/logs/`).

---

## Keyboard Shortcuts

Termon uses one clean, unified browser-style keymap everywhere (also viewable anytime inside **`⚙ Settings → Shortcuts`**):

| Action | Linux / Windows | macOS |
| --- | --- | --- |
| New Tab (in current window) | `Ctrl+T` | `Cmd+T` |
| New Window (in current folder) | `Ctrl+N` | `Cmd+N` |
| Close Pane / Tab | `Ctrl+W` | `Cmd+W` |
| Reopen Closed Tab / Pane / Batch | `Ctrl+Shift+T` | `Cmd+Shift+T` |
| New Anonymous (Incognito) Window | `Ctrl+Shift+N` | `Cmd+Shift+N` |
| Launch New Termon Window in Home (OS default) | `Ctrl+Alt+T` | — |
| Switch to Tab 1 – 9 | `Ctrl+1` .. `Ctrl+9` | `Cmd+1` .. `Cmd+9` |
| Next / Previous Tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Split Vertically (Left / Right) | `Ctrl+Shift+E` | `Cmd+Shift+E` |
| Split Horizontally (Top / Bottom) | `Ctrl+Shift+O` | `Cmd+Shift+O` |
| Focus Adjacent Pane | `Alt+Arrows` | `Cmd+Alt+Arrows` / `Alt+Up/Down` |
| Maximize / Restore Split Pane | `Ctrl+Shift+X` | `Cmd+Shift+X` |
| Zoom Terminal Text In / Out / Reset | `Ctrl++` / `Ctrl+-` / `Ctrl+0` | `Cmd++` / `Cmd+-` / `Cmd+0` |
| Session History Explorer | `Ctrl+H` | `Cmd+H` / `Cmd+Y` |
| Toggle Command Log Sidebar | `Ctrl+Shift+L` | `Cmd+Shift+L` |
| Find in Active Pane | `Ctrl+Shift+F` | `Cmd+Shift+F` |
| Open Settings | `Ctrl+,` | `Cmd+,` |
| Copy | `Ctrl+C` (with selection) / `Ctrl+Shift+C` | `Cmd+C` |
| Interrupt Foreground Process (`SIGINT`) | `Ctrl+C` (no selection) | `Ctrl+C` |
| Paste | `Ctrl+V` / `Ctrl+Shift+V` | `Cmd+V` |
| Open Link in Terminal | `Ctrl+Click` | `Cmd+Click` |
| Delete / Jump Word | `Ctrl+Backspace` / `Ctrl+Delete` / `Ctrl+Left/Right` | `Alt+Backspace` / `Alt+Delete` / `Alt+Left/Right` |

### Mouse & Tab Gestures

| Gesture | Action |
| --- | --- |
| Drag tab left / right | Reorder any tab (including `⏱ History` and `⚙ Settings`) |
| Drag terminal tab vertically out of tab bar | Detach live shell into a new window |
| Drag terminal tab onto another Termon window's tab bar | Merge live shell into that window |
| Right-click terminal tab | Move Tab to Window / New Window / Merge All Windows / Close |
| Middle-click tab | Close tab |
| Right-click inside terminal pane | Terminator-style context menu |
| `Shift+Right-Click` inside terminal pane | Pass right-click straight to mouse-aware TUIs (`vim`, `tmux`, `htop`) |
| Drag / double-click split divider | Resize split / reset to 50/50 |

---

## CLI Usage & Default Terminal Setup

```bash
# Open Termon in a specific folder (attaches as a tab if Termon is already running)
termon --working-directory /path/to/project
termon --cwd /path/to/project

# Force an independent new window
termon --new-window --cwd /path/to/project

# Open an Anonymous (Incognito) window
termon --incognito

# Run a command or script in Termon
termon -e htop
termon --run-file /path/to/script.py

# Register Termon as the OS default terminal & install Dolphin/Nautilus right-click menus
termon --set-default
```

### Configuration & Data Paths

| Purpose | Linux Path |
| --- | --- |
| Settings (`config.toml`) | `~/.config/termon/config.toml` |
| Session & command history (SQLite WAL) | `~/.local/share/termon/termon.db` |
| Rotating debug logs (`0600`) | `~/.local/state/termon/logs/{termon,termond}.log` |
| IPC sockets (`0600`) | `$XDG_RUNTIME_DIR/termond.sock` & `termond-ui.sock` |

*(Advanced users can also customize `undo_grace_secs`, `alt_screen_passthrough`, or `shell_integration` directly in `config.toml`.)*

---

## Building from Source

### Prerequisites

- **Rust** (stable, `>= 1.91`)
- **Node.js** (`>= 20`) and `npm`
- **Linux only (Tauri v2 system libraries):**
  ```bash
  sudo apt-get update
  sudo apt-get install -y \
    libwebkit2gtk-4.1-dev \
    libgtk-3-dev \
    libayatana-appindicator3-dev \
    librsvg2-dev \
    pkg-config
  ```

### Clone, Test & Build

```bash
git clone https://github.com/localhost-server/Termon.git
cd Termon
npm install

# Run frontend typecheck + unit/integration tests (86 tests)
npx tsc --noEmit && npm test

# Build frontend bundle (embedded into the desktop binary)
npm run build

# Run Rust workspace tests (58 tests across termon-core, termond, termon-app)
cargo test --workspace

# Build release binaries + Debian package (.deb)
cargo build --release --bin termond
cargo build --release --manifest-path src-tauri/Cargo.toml --bin termon --features custom-protocol
./scripts/build-deb.sh

# Install the .deb package
sudo apt install -y ./dist-pkg/termon_0.1.0_amd64.deb
```

## Cross-Platform Notes

- **Shell Integration:** Automatically injects non-invasive OSC 7 / OSC 133 / OSC 633 hooks (authenticated with a per-pane random nonce and local-host OSC 7 validation) for `fish`, `bash`, `zsh`, and `PowerShell` (`pwsh` / `powershell.exe`) to track live working directories, command boundaries, exit codes, and bounded output.
- **IPC Transport:** Uses Unix domain sockets on Linux/macOS and named pipes on Windows via `interprocess`.
- **CI:** Verified continuously on `ubuntu-latest`, `macos-latest`, and `windows-latest` via [`.github/workflows/ci.yml`](.github/workflows/ci.yml).

## Architecture & Code Structure

Termon follows modular separation of concerns across a Rust workspace and typed React frontend:

- `crates/termon-core` — Pure domain models & storage (`db`, `config`, `layout`, `osc`, `capture`, `resume`, `protocol`, `logging`).
- `crates/termond` — Persistent background daemon (`SessionManager`, `PtyHandle`/`PtyStreamTracker`, `DaemonServer`, OS-specific `proc_inspect`, non-invasive `shell_hooks`).
- `src-tauri` — Tauri v2 native desktop host (IPC bridge, multi-window routing, single-instance forwarding, strict CSP, OS default-terminal & file-manager integration).
- `src/` — React 19 + TypeScript + xterm.js WebGL UI (`TerminalPane`, `TabBar`, `SplitContainer`, `HistoryTab`, `SettingsTab`, `CommandLogSidebar`).

## About the Developer & Other Projects

Built by **[@localhost-server](https://github.com/localhost-server)**. Other open-source systems tools from the same author:

- **[BroCode Linux (BroCU)](https://github.com/localhost-server/brocode-linux)** — Full Ubuntu 24.04 ARM64 developer environment, Vulkan GPU & hardware bridge on Android.
- **[TorGrid](https://github.com/localhost-server/TorGrid)** — Multi-circuit Tor routing & round-robin load-balancing proxy and Android VPN gateway.

## Support Development

Termon is **100% free, open-source, offline, and ad-free**. If it helps your daily workflow, you can support ongoing development:

- **Ko-fi:** [https://ko-fi.com/kaliansh](https://ko-fi.com/kaliansh)
- **Bitcoin (`BTC`):**
  ```text
  12ED71no1Xxs7k6DXEpXTexakyisvhtGXf
  ```
- **Ethereum / ERC20 (`ETH` / `USDT` / `USDC`):**
  ```text
  0x9d7fa4d4b1daad6464d64851fa021f49f6e54836
  ```

## License

Termon is **dual-licensed** (Copyright © 2026 [localhost-server](https://github.com/localhost-server)):

1. **Open Source — [GNU General Public License v3.0 (GPLv3)](LICENSE):**
   Free to use, study, modify, and share for personal or work use. Any distributed modified or derived version **must remain open-source under GPLv3** (closed-source clones are prohibited).
2. **Commercial License:**
   If you want to embed, rebrand, white-label, or distribute Termon in a closed-source/proprietary product, contact **[localhost-server](https://github.com/localhost-server)** (`dev.kali.ansh@gmail.com`) for a commercial license.
