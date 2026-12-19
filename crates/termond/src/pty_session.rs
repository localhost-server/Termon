use crate::proc_inspect::terminate_session_jobs;
use crate::shell_hooks::ShellLaunchSpec;
use portable_pty::{native_pty_system, ChildKiller, MasterPty, PtySize};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use termon_core::capture::{
    compress_bytes, is_ignored_command, CapturedOutput, CommandOutputBuffer,
};
use termon_core::db::{normalize_stored_path, paths_equivalent};
use termon_core::osc::{OscEvent, OscParser};
use thiserror::Error;
use tokio::sync::mpsc;

/// Maximum number of lines retained in the live in-memory scrollback ring buffer per pane.
pub const SCROLLBACK_MAX_LINES: usize = 10_000;

/// Maximum UTF-8 byte length retained for a single line in the in-memory scrollback buffer.
pub const SCROLLBACK_MAX_LINE_BYTES: usize = 16 * 1024;

/// Maximum total byte budget across all lines retained in the in-memory scrollback ring buffer.
pub const SCROLLBACK_MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Maximum number of trailing scrollback lines persisted per SQLite snapshot.
pub const SCROLLBACK_SNAPSHOT_MAX_LINES: usize = 500;

const MAX_SPLIT_OSC_BYTES: usize = 4096;
const MAX_SPLIT_CSI_BYTES: usize = 256;
const PTY_CHANNEL_CAPACITY: usize = 512;

/// Errors returned while spawning or interacting with a live PTY pane.
#[derive(Debug, Error)]
pub enum PtyError {
    #[error("failed to open or spawn PTY: {0}")]
    Pty(String),
    #[error("PTY I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("PTY has already been closed")]
    Closed,
}

/// Raw events emitted by the blocking PTY reader thread.
#[derive(Debug)]
pub enum PtyReadEvent {
    Data(Vec<u8>),
    Eof(Option<i32>),
}

/// Semantic terminal events extracted from a live PTY output stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneSemanticEvent {
    CwdChanged(String),
    TitleChanged(String),
    AltScreenChanged(bool),
    ForegroundActivityChanged(Option<String>),
    CommandStarted {
        command_text: String,
        cwd: String,
        scrollback_line_anchor: i64,
    },
    CommandFinished {
        exit_code: Option<i32>,
        captured: Option<CapturedOutput>,
    },
}

/// Live PTY handle owning the master fd, writer, child killer, and reader channel.
pub struct PtyHandle {
    pane_id: String,
    shell_pid: Option<u32>,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    child_killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
}

impl PtyHandle {
    /// Spawn a new PTY running `launch_spec` at `(cols, rows)` and return the handle plus an
    /// asynchronous receiver fed by a dedicated blocking reader thread.
    pub fn spawn(
        pane_id: String,
        launch_spec: &ShellLaunchSpec,
        cols: u16,
        rows: u16,
    ) -> Result<(Arc<Self>, mpsc::Receiver<PtyReadEvent>), PtyError> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| PtyError::Pty(err.to_string()))?;

        let mut cmd = build_pty_command(&pane_id, launch_spec);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| PtyError::Pty(err.to_string()))?;
        // Drop slave immediately so master receives EOF as soon as the shell exits.
        drop(pair.slave);

        let shell_pid = child.process_id();
        let killer = child.clone_killer();
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| PtyError::Pty(err.to_string()))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| PtyError::Pty(err.to_string()))?;
        let master = Arc::new(Mutex::new(Some(pair.master)));
        let writer = Arc::new(Mutex::new(Some(writer)));
        #[cfg(windows)]
        let mut dsr_writer = Some(Arc::clone(&writer));

        let short_id: String = pane_id.chars().take(12).collect();

        // On Windows ConPTY, `conhost.exe` keeps the output pipe write-end open even after the
        // shell exits (e.g. user runs `exit`) until `ClosePseudoConsole` runs on drop of `master`.
        // Wait on the shell process in a dedicated OS-blocking thread and close `master` + `writer`
        // outside the mutex so `pty-read` drains remaining output and immediately receives EOF.
        #[cfg(windows)]
        let exit_code_slot: Arc<Mutex<Option<i32>>> = {
            let slot = Arc::new(Mutex::new(None));
            let wait_slot = Arc::clone(&slot);
            let wait_master = Arc::clone(&master);
            let wait_writer = Arc::clone(&writer);
            let wait_thread_name = format!("pty-wait-{short_id}");
            std::thread::Builder::new()
                .name(wait_thread_name)
                .spawn(move || {
                    let code = child.wait().ok().map(|status| status.exit_code() as i32);
                    if let Ok(mut guard) = wait_slot.lock() {
                        *guard = code;
                    }
                    let writer_to_drop = wait_writer.lock().ok().and_then(|mut g| g.take());
                    let master_to_drop = wait_master.lock().ok().and_then(|mut g| g.take());
                    drop(writer_to_drop);
                    drop(master_to_drop);
                })
                .map_err(PtyError::Io)?;
            slot
        };

        let (tx, rx) = mpsc::channel(PTY_CHANNEL_CAPACITY);
        let thread_name = format!("pty-read-{short_id}");
        std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let mut buf = [0u8; 8192];
                #[cfg(windows)]
                let mut startup_dsr = ConPtyStartupDsrFilter::new();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            #[cfg(windows)]
                            let chunk = {
                                let (filtered, reply_cpr) = startup_dsr.process(&buf[..n]);
                                if reply_cpr {
                                    if let Some(writer_arc) = dsr_writer.take() {
                                        if let Ok(mut guard) = writer_arc.lock() {
                                            if let Some(w) = guard.as_mut() {
                                                let _ = w.write_all(b"\x1b[1;1R");
                                                let _ = w.flush();
                                            }
                                        }
                                    }
                                } else if !startup_dsr.is_pending() {
                                    dsr_writer = None;
                                }
                                if filtered.is_empty() {
                                    continue;
                                }
                                filtered
                            };
                            #[cfg(not(windows))]
                            let chunk = buf[..n].to_vec();

                            if tx.blocking_send(PtyReadEvent::Data(chunk)).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                #[cfg(windows)]
                let exit_code = {
                    let leftover = startup_dsr.flush_carry();
                    if !leftover.is_empty() {
                        let _ = tx.blocking_send(PtyReadEvent::Data(leftover));
                    }
                    exit_code_slot.lock().ok().and_then(|guard| *guard)
                };
                #[cfg(not(windows))]
                let exit_code = child.wait().ok().map(|status| status.exit_code() as i32);
                let _ = tx.blocking_send(PtyReadEvent::Eof(exit_code));
            })
            .map_err(PtyError::Io)?;

        let handle = Arc::new(Self {
            pane_id,
            shell_pid,
            master,
            writer,
            child_killer: Mutex::new(Some(killer)),
        });

        Ok((handle, rx))
    }

    pub fn pane_id(&self) -> &str {
        &self.pane_id
    }

    pub fn shell_pid(&self) -> Option<u32> {
        self.shell_pid
    }

    /// Return the current PTY foreground process group on Unix (`tcgetpgrp`), or `None` elsewhere.
    pub fn tty_fg_pgrp(&self) -> Option<i32> {
        #[cfg(unix)]
        {
            let guard = self.master.lock().ok()?;
            guard
                .as_ref()
                .and_then(|master| master.process_group_leader())
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Write raw stdin bytes to the PTY slave.
    pub fn write_all(&self, data: &[u8]) -> Result<(), PtyError> {
        let mut guard = self.writer.lock().map_err(|_| PtyError::Closed)?;
        let Some(writer) = guard.as_mut() else {
            return Err(PtyError::Closed);
        };
        writer.write_all(data)?;
        writer.flush()?;
        Ok(())
    }

    /// Resize the PTY window dimensions.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError> {
        let guard = self.master.lock().map_err(|_| PtyError::Closed)?;
        let Some(master) = guard.as_ref() else {
            return Err(PtyError::Closed);
        };
        master
            .resize(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| PtyError::Pty(err.to_string()))
    }

    /// Tear down the PTY and all same-session child process groups without disturbing detached
    /// `setsid` processes.
    pub fn teardown(&self) {
        if let Some(pid) = self.shell_pid {
            let _ = terminate_session_jobs(pid);
        }

        // Drop writer and master outside their mutexes to close the controlling PTY fd
        // (delivering EOF/SIGHUP on Unix and running ClosePseudoConsole on Windows without
        // holding locks while the reader thread drains remaining output).
        let writer_to_drop = self.writer.lock().ok().and_then(|mut guard| guard.take());
        let master_to_drop = self.master.lock().ok().and_then(|mut guard| guard.take());
        drop(writer_to_drop);
        drop(master_to_drop);

        // Terminate the shell process itself if it survived PTY close.
        #[cfg(unix)]
        if let Some(pid) = self.shell_pid {
            use nix::sys::signal::{kill, Signal};
            use nix::unistd::Pid;
            let nix_pid = Pid::from_raw(pid as i32);
            let _ = kill(nix_pid, Signal::SIGHUP);
            std::thread::sleep(std::time::Duration::from_millis(20));
            let _ = kill(nix_pid, Signal::SIGTERM);
        }

        if let Ok(mut guard) = self.child_killer.lock() {
            if let Some(mut killer) = guard.take() {
                let _ = killer.kill();
            }
        }
    }
}

/// Intercepts the one-shot `ESC [ 6 n` (DSR) cursor-position probe that Windows ConPTY
/// (`CreatePseudoConsole` with `PSEUDOCONSOLE_INHERIT_CURSOR`) emits immediately on spawn.
///
/// ConPTY blocks all child output until it receives `ESC [ <row> ; <col> R` on stdin.
/// Answering and stripping this single startup probe inside `termond` ensures:
/// - background/hidden tabs and headless daemon sessions never deadlock waiting for a UI,
/// - xterm.js never sees the startup probe twice or injects a duplicate `\x1b[1;1R`,
/// - any later `ESC [ 6 n` from interactive TUIs (e.g. `agy`, `vim`) passes straight through.
#[cfg_attr(not(windows), allow(dead_code))]
struct ConPtyStartupDsrFilter {
    pending: bool,
    bytes_seen: usize,
    carry: Vec<u8>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ConPtyStartupDsrFilter {
    const DSR: &'static [u8] = b"\x1b[6n";
    const MAX_STARTUP_SCAN_BYTES: usize = 256;

    fn new() -> Self {
        Self {
            pending: true,
            bytes_seen: 0,
            carry: Vec::new(),
        }
    }

    fn is_pending(&self) -> bool {
        self.pending
    }

    fn flush_carry(&mut self) -> Vec<u8> {
        self.pending = false;
        std::mem::take(&mut self.carry)
    }

    /// Process a raw PTY output chunk. Returns `(bytes_to_forward, should_reply_cpr)`.
    fn process(&mut self, incoming: &[u8]) -> (Vec<u8>, bool) {
        if !self.pending {
            return (incoming.to_vec(), false);
        }

        let mut combined = if self.carry.is_empty() {
            incoming.to_vec()
        } else {
            let mut buf = std::mem::take(&mut self.carry);
            buf.extend_from_slice(incoming);
            buf
        };

        if let Some(pos) = combined
            .windows(Self::DSR.len())
            .position(|window| window == Self::DSR)
        {
            combined.drain(pos..pos + Self::DSR.len());
            self.pending = false;
            return (combined, true);
        }

        if self.bytes_seen.saturating_add(combined.len()) >= Self::MAX_STARTUP_SCAN_BYTES {
            self.pending = false;
            return (combined, false);
        }

        let max_prefix = (Self::DSR.len() - 1).min(combined.len());
        for prefix_len in (1..=max_prefix).rev() {
            if combined.ends_with(&Self::DSR[..prefix_len]) {
                let split_at = combined.len() - prefix_len;
                self.carry = combined.split_off(split_at);
                break;
            }
        }
        self.bytes_seen = self.bytes_seen.saturating_add(combined.len());
        (combined, false)
    }
}

/// Build the `portable_pty::CommandBuilder` for spawning a pane shell.
///
/// On Linux systems running a systemd user manager, each pane is launched inside its own
/// transient systemd user scope (`systemd-run --user --scope --quiet --collect`) so `systemd-oomd`
/// evaluates memory pressure per tab instead of killing `termond` and every open terminal at once.
fn build_pty_command(pane_id: &str, launch_spec: &ShellLaunchSpec) -> portable_pty::CommandBuilder {
    #[cfg(target_os = "linux")]
    if let Some(systemd_run) = linux_systemd_run_for_pane() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SCOPE_SEQ: AtomicU64 = AtomicU64::new(1);

        let seq = SCOPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let short_id: String = pane_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect();
        let unit_tag = if short_id.is_empty() {
            "pane".to_string()
        } else {
            short_id
        };
        let unit_name = format!("termon-pane-{unit_tag}-{}-{seq}", std::process::id());

        let mut cmd = portable_pty::CommandBuilder::new(systemd_run);
        cmd.arg("--user");
        cmd.arg("--scope");
        cmd.arg("--quiet");
        cmd.arg("--collect");
        cmd.arg(format!("--unit={unit_name}"));
        cmd.arg(format!("--description=Termon Pane {unit_tag}"));
        cmd.arg("--");
        cmd.arg(&launch_spec.program);
        for arg in &launch_spec.args {
            cmd.arg(arg);
        }
        cmd.cwd(&launch_spec.cwd);
        for key in &launch_spec.env_remove {
            cmd.env_remove(key);
        }
        for (key, val) in &launch_spec.env_set {
            cmd.env(key, val);
        }
        return cmd;
    }

    let _ = pane_id;
    launch_spec.to_command_builder()
}

#[cfg(target_os = "linux")]
fn linux_systemd_run_for_pane() -> Option<&'static std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    static SYSTEMD_RUN: OnceLock<Option<PathBuf>> = OnceLock::new();
    SYSTEMD_RUN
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
            .or_else(|| {
                std::env::var_os("PATH").and_then(|paths| {
                    std::env::split_paths(&paths)
                        .map(|dir| dir.join("systemd-run"))
                        .find(|p| p.is_file())
                })
            })?;

            let probe_ok = Command::new(&candidate)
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

            probe_ok.then_some(candidate)
        })
        .as_ref()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptPhase {
    Idle,
    Prompt,
    CommandInput,
    CommandOutput,
}

#[derive(Debug, Clone)]
enum SplitState {
    Normal,
    Esc,
    EscIntermediate,
    Osc { buf: Vec<u8>, overflow: bool },
    OscEsc { buf: Vec<u8>, overflow: bool },
    Csi { buf: Vec<u8>, overflow: bool },
}

/// Stateful per-pane PTY output tracker maintaining a 10,000-line scrollback ring buffer,
/// `OscParser`, bounded `CommandOutputBuffer`, and command line extraction.
#[derive(Debug)]
pub struct PtyStreamTracker {
    osc_parser: OscParser,
    split_state: SplitState,
    phase: PromptPhase,
    cwd: String,
    title: String,
    alt_screen: bool,
    output_capture_cap_bytes: usize,
    cmd_echo_buf: Vec<u8>,
    pending_exact_command: Option<String>,
    pending_input_lines: VecDeque<String>,
    current_input_line: String,
    input_in_escape: bool,
    output_buf: Option<CommandOutputBuffer>,
    current_command_ignored: bool,
    scrollback: VecDeque<String>,
    scrollback_bytes: usize,
    partial_line: String,
    utf8_carry: Vec<u8>,
    total_lines_seen: u64,
}

/// Resolve the local machine hostname for validating OSC 7 `file://<host>/...` CWD updates.
pub fn local_hostname() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(name) = std::str::from_utf8(&buf[..end]) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        if let Ok(raw) = std::fs::read_to_string("/etc/hostname") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

impl PtyStreamTracker {
    pub fn new(initial_cwd: String, title: String, output_capture_cap_bytes: usize) -> Self {
        Self::with_security(initial_cwd, title, output_capture_cap_bytes, None, None)
    }

    pub fn with_security(
        initial_cwd: String,
        title: String,
        output_capture_cap_bytes: usize,
        expected_nonce: Option<String>,
        expected_host: Option<String>,
    ) -> Self {
        Self {
            osc_parser: OscParser::with_security(expected_nonce, expected_host),
            split_state: SplitState::Normal,
            phase: PromptPhase::Idle,
            cwd: normalize_stored_path(&initial_cwd),
            title,
            alt_screen: false,
            output_capture_cap_bytes,
            cmd_echo_buf: Vec::new(),
            pending_exact_command: None,
            pending_input_lines: VecDeque::new(),
            current_input_line: String::new(),
            input_in_escape: false,
            output_buf: None,
            current_command_ignored: false,
            scrollback: VecDeque::with_capacity(1024),
            scrollback_bytes: 0,
            partial_line: String::new(),
            utf8_carry: Vec::new(),
            total_lines_seen: 0,
        }
    }

    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    pub fn set_cwd(&mut self, cwd: String) {
        self.cwd = cwd;
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn alt_screen(&self) -> bool {
        self.alt_screen
    }

    pub fn set_output_capture_cap_bytes(&mut self, cap: usize) {
        self.output_capture_cap_bytes = cap;
    }

    /// Return all lines currently in the 10,000-line scrollback ring buffer (plus any partial line).
    pub fn scrollback_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.scrollback.iter().cloned().collect();
        if !self.partial_line.is_empty() {
            lines.push(self.partial_line.clone());
        }
        lines
    }

    /// Return total bytes currently stored across the in-memory scrollback lines and partial line.
    pub fn scrollback_total_bytes(&self) -> usize {
        self.scrollback_bytes + self.partial_line.len()
    }

    /// Clear the in-memory scrollback ring buffer (e.g. when the shell emits `CSI 2 J`,
    /// `CSI 3 J`, or `ESC c` while not in alternate-screen mode).
    pub fn clear_scrollback(&mut self) {
        self.scrollback.clear();
        self.scrollback_bytes = 0;
        self.partial_line.clear();
        self.utf8_carry.clear();
        self.total_lines_seen = 0;
    }

    /// Seed the in-memory scrollback ring buffer with previously persisted scrollback when
    /// restoring a pane, without re-triggering OSC/command parsing. Subsequent live PTY output
    /// appends cleanly beneath the restored lines so future checkpoints and shutdowns preserve
    /// prior history across unlimited restarts.
    pub fn seed_scrollback(&mut self, restored_text: &str) {
        let trimmed = trim_trailing_empty_prompt(restored_text);
        if trimmed.is_empty() {
            return;
        }
        self.push_scrollback_str(trimmed);
        self.push_scrollback_str("\n");
    }

    /// Extract up to the trailing [`SCROLLBACK_SNAPSHOT_MAX_LINES`] (500) lines for SQLite
    /// snapshot persistence without running compression while holding a lock.
    pub fn scrollback_snapshot_raw(&self) -> (i64, String) {
        let has_partial = !self.partial_line.is_empty();
        let total = self.scrollback.len() + usize::from(has_partial);
        let take = total.min(SCROLLBACK_SNAPSHOT_MAX_LINES);
        let skip = total - take;

        let mut joined = String::new();
        let mut first = true;
        for line in self.scrollback.iter().skip(skip) {
            if !first {
                joined.push('\n');
            }
            joined.push_str(line);
            first = false;
        }
        if has_partial && take > 0 {
            if !first {
                joined.push('\n');
            }
            joined.push_str(&self.partial_line);
        }
        (take as i64, joined)
    }

    /// Compress up to the trailing [`SCROLLBACK_SNAPSHOT_MAX_LINES`] (500) scrollback lines for
    /// SQLite snapshot persistence.
    pub fn compressed_scrollback(&self) -> std::io::Result<(i64, Vec<u8>)> {
        let (line_count, joined) = self.scrollback_snapshot_raw();
        let compressed = compress_bytes(joined.as_bytes())?;
        Ok((line_count, compressed))
    }

    /// Record raw user keystrokes written to the PTY as a fallback source of submitted command
    /// text (preserving leading spaces for `is_ignored_command`).
    pub fn record_input(&mut self, data: &[u8]) {
        for &byte in data {
            if self.input_in_escape {
                if (0x40..=0x7e).contains(&byte) {
                    self.input_in_escape = false;
                }
                continue;
            }
            match byte {
                0x1b => {
                    self.input_in_escape = true;
                }
                b'\r' | b'\n' => {
                    let line = std::mem::take(&mut self.current_input_line);
                    if !line.is_empty() {
                        if self.pending_input_lines.len() >= 32 {
                            self.pending_input_lines.pop_front();
                        }
                        self.pending_input_lines.push_back(line);
                    }
                }
                0x08 | 0x7f => {
                    self.current_input_line.pop();
                }
                0x03 | 0x15 => {
                    self.current_input_line.clear();
                }
                0x20..=0x7e if self.current_input_line.len() < 4096 => {
                    self.current_input_line.push(byte as char);
                }
                _ => {}
            }
        }
    }

    /// Ingest a chunk of raw PTY output bytes, updating the scrollback ring buffer and extracting
    /// semantic shell integration events in exact stream order.
    pub fn feed_output(&mut self, bytes: &[u8]) -> Vec<PaneSemanticEvent> {
        let mut events = Vec::new();
        let mut scrollback_start = 0usize;
        let mut idx = 0;
        while idx < bytes.len() {
            if matches!(self.split_state, SplitState::Normal) {
                let start = idx;
                while idx < bytes.len() && bytes[idx] != 0x1b {
                    idx += 1;
                }
                if idx > start {
                    self.push_plain_bytes(&bytes[start..idx]);
                }
                if idx < bytes.len() && bytes[idx] == 0x1b {
                    self.split_state = SplitState::Esc;
                    idx += 1;
                }
                continue;
            }

            let byte = bytes[idx];
            idx += 1;
            let state = std::mem::replace(&mut self.split_state, SplitState::Normal);
            match state {
                SplitState::Normal => unreachable!(),
                SplitState::Esc => match byte {
                    b']' => {
                        self.split_state = SplitState::Osc {
                            buf: Vec::new(),
                            overflow: false,
                        };
                    }
                    b'[' => {
                        self.split_state = SplitState::Csi {
                            buf: Vec::new(),
                            overflow: false,
                        };
                    }
                    b'c' => {
                        // `ESC c` (RIS — full terminal reset, e.g. `reset` command).
                        if !self.alt_screen {
                            self.clear_scrollback();
                            scrollback_start = idx;
                        }
                        self.split_state = SplitState::Normal;
                    }
                    0x20..=0x2f => {
                        // ISO-2022 / VT100 intermediate escape sequence (e.g. `ESC ( B`, `ESC ) 0`).
                        // Swallow it so charset resets never pollute command echo or plain output.
                        self.split_state = SplitState::EscIntermediate;
                    }
                    0x1b => {
                        self.split_state = SplitState::Esc;
                    }
                    _ => {
                        // Discard 2-byte ESC sequences (e.g. `ESC =`, `ESC >`, `ESC 7`, `ESC 8`).
                        self.split_state = SplitState::Normal;
                    }
                },
                SplitState::EscIntermediate => match byte {
                    0x20..=0x2f => {
                        self.split_state = SplitState::EscIntermediate;
                    }
                    0x1b => {
                        self.split_state = SplitState::Esc;
                    }
                    _ => {
                        // Final byte (typically 0x30..=0x7e) completes the intermediate ESC sequence.
                        self.split_state = SplitState::Normal;
                    }
                },
                SplitState::Osc { mut buf, overflow } => match byte {
                    0x07 => {
                        if scrollback_start < idx {
                            self.append_scrollback(&bytes[scrollback_start..idx]);
                            scrollback_start = idx;
                        }
                        if !overflow {
                            self.handle_osc_sequence(&buf, &mut events);
                        }
                        self.split_state = SplitState::Normal;
                    }
                    0x1b => {
                        self.split_state = SplitState::OscEsc { buf, overflow };
                    }
                    other => {
                        let next_overflow = if overflow {
                            true
                        } else if buf.len() < MAX_SPLIT_OSC_BYTES {
                            buf.push(other);
                            false
                        } else {
                            true
                        };
                        self.split_state = SplitState::Osc {
                            buf,
                            overflow: next_overflow,
                        };
                    }
                },
                SplitState::OscEsc { buf, overflow } => match byte {
                    b'\\' => {
                        if scrollback_start < idx {
                            self.append_scrollback(&bytes[scrollback_start..idx]);
                            scrollback_start = idx;
                        }
                        if !overflow {
                            self.handle_osc_sequence(&buf, &mut events);
                        }
                        self.split_state = SplitState::Normal;
                    }
                    b']' => {
                        self.split_state = SplitState::Osc {
                            buf: Vec::new(),
                            overflow: false,
                        };
                    }
                    b'[' => {
                        self.split_state = SplitState::Csi {
                            buf: Vec::new(),
                            overflow: false,
                        };
                    }
                    0x1b => {
                        self.split_state = SplitState::Esc;
                    }
                    _ => {
                        self.split_state = SplitState::Normal;
                    }
                },
                SplitState::Csi { mut buf, overflow } => match byte {
                    0x1b => {
                        self.split_state = SplitState::Esc;
                    }
                    0x18 | 0x1a => {
                        self.split_state = SplitState::Normal;
                    }
                    0x40..=0x7e => {
                        if !overflow {
                            self.handle_csi_sequence(&buf, byte, &mut events);
                            // `CSI 2 J` (Erase Display) and `CSI 3 J` (Erase Scrollback) clear
                            // the visible terminal state (e.g. `clear`, `tput clear`, `Ctrl+L`)
                            // when not inside an alternate-screen TUI app.
                            if !self.alt_screen
                                && byte == b'J'
                                && matches!(buf.as_slice(), b"2" | b"3")
                            {
                                self.clear_scrollback();
                                scrollback_start = idx;
                            }
                        }
                        self.split_state = SplitState::Normal;
                    }
                    0x20..=0x3f => {
                        let next_overflow = if overflow {
                            true
                        } else if buf.len() < MAX_SPLIT_CSI_BYTES {
                            buf.push(byte);
                            false
                        } else {
                            true
                        };
                        self.split_state = SplitState::Csi {
                            buf,
                            overflow: next_overflow,
                        };
                    }
                    _ => {
                        self.split_state = SplitState::Csi { buf, overflow };
                    }
                },
            }
        }

        if scrollback_start < bytes.len() {
            self.append_scrollback(&bytes[scrollback_start..]);
        }

        events
    }

    fn push_plain_bytes(&mut self, slice: &[u8]) {
        match self.phase {
            PromptPhase::CommandInput => {
                if self.cmd_echo_buf.len() < 4096 {
                    let rem = 4096 - self.cmd_echo_buf.len();
                    let take = rem.min(slice.len());
                    self.cmd_echo_buf.extend_from_slice(&slice[..take]);
                }
            }
            PromptPhase::CommandOutput => {
                if let Some(buf) = self.output_buf.as_mut() {
                    buf.push(slice);
                }
            }
            PromptPhase::Idle | PromptPhase::Prompt => {}
        }
    }

    fn handle_osc_sequence(&mut self, payload: &[u8], events: &mut Vec<PaneSemanticEvent>) {
        let mut seq = Vec::with_capacity(payload.len() + 3);
        seq.extend_from_slice(b"\x1b]");
        seq.extend_from_slice(payload);
        seq.push(0x07);

        let parsed = self.osc_parser.feed(&seq);
        if parsed.is_empty() {
            // Handle OSC 0 / OSC 2 window title updates.
            if let Ok(text) = std::str::from_utf8(payload) {
                if let Some((code, title)) = text.split_once(';') {
                    if matches!(code, "0" | "2") {
                        let normalized = normalize_osc_title(title);
                        if !normalized.is_empty() && normalized != self.title {
                            self.title = normalized;
                            events.push(PaneSemanticEvent::TitleChanged(self.title.clone()));
                        }
                    }
                }
            }
            return;
        }

        for ev in parsed {
            self.apply_osc_event(ev, events);
        }
    }

    fn handle_csi_sequence(
        &mut self,
        params: &[u8],
        final_byte: u8,
        events: &mut Vec<PaneSemanticEvent>,
    ) {
        let mut seq = Vec::with_capacity(params.len() + 3);
        seq.extend_from_slice(b"\x1b[");
        seq.extend_from_slice(params);
        seq.push(final_byte);

        let parsed = self.osc_parser.feed(&seq);
        if parsed.is_empty() {
            // Preserve ANSI styling CSI sequences in command output, but skip them while reading
            // echoed command input (e.g. readline's bracketed paste CSI ?2004h/l).
            if self.phase == PromptPhase::CommandOutput {
                if let Some(buf) = self.output_buf.as_mut() {
                    buf.push(&seq);
                }
            }
            return;
        }

        for ev in parsed {
            self.apply_osc_event(ev, events);
        }
    }

    fn apply_osc_event(&mut self, ev: OscEvent, events: &mut Vec<PaneSemanticEvent>) {
        match ev {
            OscEvent::CwdChanged(new_cwd) => {
                let normalized = normalize_stored_path(&new_cwd);
                if !normalized.is_empty() {
                    let changed = !paths_equivalent(&self.cwd, &normalized);
                    self.cwd = normalized.clone();
                    if changed {
                        events.push(PaneSemanticEvent::CwdChanged(normalized));
                    }
                }
            }
            OscEvent::PromptStart => {
                self.phase = PromptPhase::Prompt;
                self.cmd_echo_buf.clear();
                self.pending_exact_command = None;
            }
            OscEvent::CommandStart => {
                self.phase = PromptPhase::CommandInput;
                self.cmd_echo_buf.clear();
                self.pending_exact_command = None;
            }
            OscEvent::CommandLine(cmd) => {
                self.pending_exact_command = Some(cmd);
            }
            OscEvent::CommandExecuted => {
                let exact_cmd = self.pending_exact_command.take();
                let echo_text = clean_command_echo(&self.cmd_echo_buf);
                self.cmd_echo_buf.clear();
                let input_fallback = self.pending_input_lines.pop_front();
                let raw_cmd = if let Some(cmd) = exact_cmd.filter(|c| !c.trim().is_empty()) {
                    cmd
                } else if !echo_text.trim().is_empty() {
                    echo_text
                } else {
                    input_fallback.clone().unwrap_or_default()
                };

                let ignored_via_input = input_fallback
                    .as_deref()
                    .is_some_and(|inp| is_ignored_command(inp) && inp.trim() == raw_cmd.trim());

                if raw_cmd.trim().is_empty() || is_ignored_command(&raw_cmd) || ignored_via_input {
                    self.current_command_ignored = true;
                    self.phase = PromptPhase::CommandOutput;
                    self.output_buf = None;
                    if !raw_cmd.trim().is_empty() {
                        events.push(PaneSemanticEvent::ForegroundActivityChanged(Some(
                            "running".to_string(),
                        )));
                    }
                } else {
                    self.current_command_ignored = false;
                    self.phase = PromptPhase::CommandOutput;
                    self.output_buf = Some(CommandOutputBuffer::new(self.output_capture_cap_bytes));
                    events.push(PaneSemanticEvent::CommandStarted {
                        command_text: raw_cmd.trim_end().to_string(),
                        cwd: self.cwd.clone(),
                        scrollback_line_anchor: self.total_lines_seen as i64,
                    });
                }
            }
            OscEvent::CommandFinished(exit_code) => {
                if !self.current_command_ignored {
                    if let Some(buf) = self.output_buf.take() {
                        events.push(PaneSemanticEvent::CommandFinished {
                            exit_code,
                            captured: Some(buf.finish()),
                        });
                    }
                } else {
                    events.push(PaneSemanticEvent::ForegroundActivityChanged(None));
                }
                self.current_command_ignored = false;
                self.output_buf = None;
                self.phase = PromptPhase::Idle;
            }
            OscEvent::AltScreenChanged(active) => {
                if self.alt_screen != active {
                    self.alt_screen = active;
                    events.push(PaneSemanticEvent::AltScreenChanged(active));
                }
            }
        }
    }

    fn append_scrollback(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut combined;
        let slice = if self.utf8_carry.is_empty() {
            bytes
        } else {
            combined = std::mem::take(&mut self.utf8_carry);
            combined.extend_from_slice(bytes);
            combined.as_slice()
        };

        let mut offset = 0;
        while offset < slice.len() {
            match std::str::from_utf8(&slice[offset..]) {
                Ok(valid) => {
                    self.push_scrollback_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        let valid = &slice[offset..offset + valid_len];
                        if let Ok(s) = std::str::from_utf8(valid) {
                            self.push_scrollback_str(s);
                        }
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            self.push_scrollback_str("\u{FFFD}");
                            offset += valid_len + bad_len;
                        }
                        None => {
                            // Incomplete trailing UTF-8 sequence; carry over to next read.
                            self.utf8_carry
                                .extend_from_slice(&slice[offset + valid_len..]);
                            break;
                        }
                    }
                }
            }
        }
    }

    fn push_scrollback_str(&mut self, text: &str) {
        let mut parts = text.split('\n');
        if let Some(first) = parts.next() {
            append_capped_line(&mut self.partial_line, first);
        }
        for part in parts {
            let line = std::mem::take(&mut self.partial_line);
            let line_len = line.len();
            while self.scrollback.len() >= SCROLLBACK_MAX_LINES
                || (self.scrollback_bytes.saturating_add(line_len) > SCROLLBACK_MAX_TOTAL_BYTES
                    && !self.scrollback.is_empty())
            {
                if let Some(evicted) = self.scrollback.pop_front() {
                    self.scrollback_bytes = self.scrollback_bytes.saturating_sub(evicted.len());
                } else {
                    break;
                }
            }
            self.scrollback_bytes = self.scrollback_bytes.saturating_add(line_len);
            self.scrollback.push_back(line);
            self.total_lines_seen = self.total_lines_seen.saturating_add(1);
            append_capped_line(&mut self.partial_line, part);
        }
    }
}

/// Append `piece` onto `buf` up to [`SCROLLBACK_MAX_LINE_BYTES`], preserving UTF-8 char boundaries.
fn append_capped_line(buf: &mut String, piece: &str) {
    if buf.len() >= SCROLLBACK_MAX_LINE_BYTES || piece.is_empty() {
        return;
    }
    let remaining = SCROLLBACK_MAX_LINE_BYTES - buf.len();
    if piece.len() <= remaining {
        buf.push_str(piece);
        return;
    }
    let mut end = remaining;
    while end > 0 && !piece.is_char_boundary(end) {
        end -= 1;
    }
    buf.push_str(&piece[..end]);
}

/// Check whether a single terminal line segment retains any visible non-whitespace characters
/// after skipping ANSI/VT escape sequences and honoring full-line clears (`\r\x1b[K`,
/// `\r\x1b[0K`, `\x1b[2K`, such as Fish's `⏎   ...\r⏎ \r\x1b[K` partial-line probe).
fn has_visible_terminal_text(segment: &str) -> bool {
    let mut effective_start = 0;
    for marker in ["\r\x1b[K", "\r\x1b[0K", "\x1b[2K"] {
        if let Some(pos) = segment.rfind(marker) {
            effective_start = effective_start.max(pos + marker.len());
        }
    }
    let bytes = &segment.as_bytes()[effective_start..];
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b']' | b'P' | b'_' | b'^' | b'X' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                b'[' => {
                    i += 1;
                    while i < bytes.len() {
                        let c = bytes[i];
                        i += 1;
                        if (0x40..=0x7e).contains(&c) {
                            break;
                        }
                    }
                }
                0x20..=0x2f => {
                    i += 1;
                    while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        if b > 0x20 && b != 0x7f {
            return true;
        }
        i += 1;
    }
    false
}

/// Strip a trailing unexecuted prompt (`OSC 133;A` with no subsequent `OSC 133;C`) and any
/// preceding invisible escape-sequence-only prefix on that same line, so re-seeding restored
/// scrollback across restarts neither duplicates prompts nor accumulates blank lines.
pub(crate) fn trim_trailing_empty_prompt(text: &str) -> &str {
    let Some(last_prompt_idx) = text.rfind("\x1b]133;A") else {
        return text.trim_end_matches(['\r', '\n']);
    };
    let tail = &text[last_prompt_idx..];
    if tail.contains("\x1b]133;C") {
        return text.trim_end_matches(['\r', '\n']);
    }
    let before = &text[..last_prompt_idx];
    let cut = match before.rfind('\n') {
        Some(nl_idx) => {
            if has_visible_terminal_text(&before[nl_idx + 1..]) {
                before
            } else {
                &before[..nl_idx]
            }
        }
        None => {
            if has_visible_terminal_text(before) {
                before
            } else {
                ""
            }
        }
    };
    cut.trim_end_matches(['\r', '\n'])
}

/// Clean echoed command input collected between `OSC 133;B` and `OSC 133;C`.
/// Preserves leading spaces so `is_ignored_command` (`HISTCONTROL=ignorespace`) remains intact.
fn clean_command_echo(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\x08' | '\x7f' => {
                out.pop();
            }
            '\r' | '\x07' => {}
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' => {}
            _ => out.push(ch),
        }
    }
    let without_leading_newlines = out.trim_start_matches('\n');
    without_leading_newlines
        .trim_end_matches(['\n', '\r'])
        .to_string()
}

/// Normalize noisy Windows ConPTY default titles (such as
/// `C:\windows\System32\WindowsPowerShell\v1.0\powershell.exe`) into concise shell names while
/// leaving custom titles untouched.
fn normalize_osc_title(raw: &str) -> String {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let looks_like_windows_exe = bytes.len() > 6
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if looks_like_windows_exe {
        let base = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
        if base.eq_ignore_ascii_case("powershell.exe") || base.eq_ignore_ascii_case("pwsh.exe") {
            return "PowerShell".to_string();
        }
        if base.eq_ignore_ascii_case("cmd.exe") {
            return "Command Prompt".to_string();
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_splits_single_chunk_command_lifecycle_and_respects_ignorespace() {
        let mut tracker = PtyStreamTracker::new("/home/user".into(), "bash".into(), 65_536);

        let chunk = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[?2004hcd /tmp && echo hello\x1b[?2004l\r\n",
            "\x1b]133;C\x07",
            "hello\r\n",
            "\x1b]133;D;0\x07",
            "\x1b]7;file://localhost/tmp\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            " secret_password\r\n",
            "\x1b]133;C\x07",
            "ignored output\r\n",
            "\x1b]133;D;0\x07",
        );

        let events = tracker.feed_output(chunk.as_bytes());
        assert!(events.iter().any(|e| matches!(
            e,
            PaneSemanticEvent::CommandStarted { command_text, .. }
                if command_text == "cd /tmp && echo hello"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            PaneSemanticEvent::CommandFinished {
                exit_code: Some(0),
                captured: Some(cap)
            } if !cap.truncated && String::from_utf8_lossy(&cap.raw_bytes).contains("hello")
        )));
        assert!(events
            .iter()
            .any(|e| matches!(e, PaneSemanticEvent::CwdChanged(p) if p == "/tmp")));
        assert!(!events.iter().any(|e| matches!(
            e,
            PaneSemanticEvent::CommandStarted { command_text, .. }
                if command_text.contains("secret_password")
        )));
    }

    #[test]
    fn tracker_prefers_osc633_command_line_and_strips_vt100_charset_resets() {
        let mut tracker = PtyStreamTracker::new("/home/kali".into(), "fish".into(), 65_536);

        // Simulate Fish redrawing its `(base)` right-prompt with `\x1b(B` charset resets during
        // command editing, followed by our `OSC 633;E;` preexec hook and output containing `\x1b(B`.
        let chunk = concat!(
            "\x1b]133;A\x07dev@kali ~> \x1b]133;B\x07",
            "(base) \x1b(Bl(base) \x1b(Bls(base) \x1b(B\r\n",
            "\x1b]633;E;ls%20-la\x07\x1b]133;C\x07",
            "\x1b(B\x1b[m2026-01-07-ZAP-Report-\r\n",
            "\x1b]133;D;0\x07",
        );

        let events = tracker.feed_output(chunk.as_bytes());
        assert!(events.iter().any(|e| matches!(
            e,
            PaneSemanticEvent::CommandStarted { command_text, .. }
                if command_text == "ls -la"
        )));
        let finished = events.iter().find_map(|e| match e {
            PaneSemanticEvent::CommandFinished {
                exit_code: Some(0),
                captured: Some(cap),
            } => Some(String::from_utf8_lossy(&cap.raw_bytes).into_owned()),
            _ => None,
        });
        let output = finished.expect("command finished output");
        assert!(
            !output.contains('\x1b') || !output.contains("(B"),
            "charset reset ESC ( B must not leak into captured output: {output:?}"
        );
        assert!(output.contains("2026-01-07-ZAP-Report-"));
    }

    #[test]
    fn tracker_scrollback_caps_at_ten_thousand_lines() {
        let mut tracker = PtyStreamTracker::new("/tmp".into(), "bash".into(), 65_536);
        for i in 0..10_050 {
            let line = format!("line-{i}\n");
            tracker.feed_output(line.as_bytes());
        }
        let lines = tracker.scrollback_lines();
        assert_eq!(lines.len(), SCROLLBACK_MAX_LINES);
        assert_eq!(lines.first().map(String::as_str), Some("line-50"));
        assert_eq!(lines.last().map(String::as_str), Some("line-10049"));

        let (snap_lines, compressed) = tracker.compressed_scrollback().expect("compress snapshot");
        assert_eq!(snap_lines, SCROLLBACK_SNAPSHOT_MAX_LINES as i64);
        let decompressed =
            termon_core::capture::decompress_bytes(&compressed).expect("decompress snapshot");
        let text = String::from_utf8(decompressed).expect("valid utf8");
        let parsed: Vec<&str> = text.lines().collect();
        assert_eq!(parsed.len(), SCROLLBACK_SNAPSHOT_MAX_LINES);
        assert_eq!(parsed.first().copied(), Some("line-9550"));
        assert_eq!(parsed.last().copied(), Some("line-10049"));
    }

    #[test]
    fn tracker_seed_scrollback_preserves_output_across_multiple_restarts_without_duplicating_prompts(
    ) {
        // Run 1: user runs `ls`, shell emits output and a fresh idle Fish prompt.
        let mut run1 = PtyStreamTracker::new("/home/kali".into(), "fish".into(), 65_536);
        let run1_stream = concat!(
            "\x1b[?2004h\x1b]7;file://kali/home/dev\x07\x1b]0;fish /home/kali\x07\x1b[30m\x1b(B\x1b[m\r",
            "\x1b]133;A\x07dev@kali ~> \x1b]133;B\x07ls\r\n",
            "\x1b]633;E;ls\x07\x1b]133;C\x07",
            "Cargo.toml  README.md\r\n",
            "\x1b]133;D;0\x07\x1b]7;file://kali/home/dev\x07\x1b]0;fish /home/kali\x07\x1b[30m\x1b(B\x1b[m\r",
            "\x1b]133;A\x07dev@kali ~> \x1b]133;B\x07(base)",
        );
        run1.feed_output(run1_stream.as_bytes());
        let (_, snap1) = run1.compressed_scrollback().expect("compress run1");
        let text1 = String::from_utf8(
            termon_core::capture::decompress_bytes(&snap1).expect("decompress run1"),
        )
        .expect("utf8 run1");

        // Run 2: restored pane seeds scrollback from Run 1 and receives ONLY a fresh idle prompt
        // (user closes Termon without running any new command).
        let mut run2 = PtyStreamTracker::new("/home/kali".into(), "fish".into(), 65_536);
        run2.seed_scrollback(&text1);
        let fresh_prompt = concat!(
            "\x1b[?2004h\x1b]7;file://kali/home/dev\x07\x1b]0;fish /home/kali\x07\x1b[30m\x1b(B\x1b[m\r",
            "\x1b]133;A\x07dev@kali ~> \x1b]133;B\x07(base)",
        );
        let evs = run2.feed_output(fresh_prompt.as_bytes());
        assert!(
            !evs.iter()
                .any(|e| matches!(e, PaneSemanticEvent::CommandStarted { .. })),
            "seeding scrollback must not trigger semantic command capture"
        );
        let (_, snap2) = run2.compressed_scrollback().expect("compress run2");
        let text2 = String::from_utf8(
            termon_core::capture::decompress_bytes(&snap2).expect("decompress run2"),
        )
        .expect("utf8 run2");

        // Run 3: restored from Run 2 must still contain `ls` and `Cargo.toml  README.md`,
        // with no blank line drift and no duplicate idle prompt.
        assert!(
            text2.contains("Cargo.toml  README.md"),
            "Run 2 snapshot must preserve Run 1 output: {text2:?}"
        );
        assert_eq!(
            text2.matches("\x1b]133;A").count(),
            2,
            "Run 2 snapshot should have only the `ls` prompt + 1 live idle prompt: {text2:?}"
        );
        assert_eq!(
            trim_trailing_empty_prompt(&text2),
            trim_trailing_empty_prompt(&text1),
            "Repeated close/reopen cycles must be idempotent"
        );

        // Prompt-only snapshot with leading Fish OSC/CSI setup codes trims completely to empty.
        assert_eq!(trim_trailing_empty_prompt(fresh_prompt), "");

        // Fish's partial-line probe (`⏎   ...\r⏎ \r\x1b[K`) right before `OSC 133;A` is erased
        // on-screen by `\r\x1b[K` and must not leave a phantom blank line on restore.
        let with_fish_probe = concat!(
            "\x1b]133;A\x07kali> \x1b]133;B\x07ls\r\n",
            "\x1b]133;C\x07Cargo.toml\r\n",
            "\x1b]133;D;0\x07\x1b[2m⏎\x1b(B\x1b[m        \r⏎ \r\x1b[K",
            "\x1b]7;file://kali/home/dev\x07\x1b[?2004h\x1b]0;fish /home/kali\x07\x1b[30m\x1b(B\x1b[m",
            "\x1b]133;A\x07kali> \x1b]133;B\x07(base)",
        );
        assert_eq!(
            trim_trailing_empty_prompt(with_fish_probe),
            "\x1b]133;A\x07kali> \x1b]133;B\x07ls\r\n\x1b]133;C\x07Cargo.toml"
        );
    }

    #[test]
    fn tracker_clears_scrollback_on_clear_and_reset_but_preserves_during_alt_screen() {
        let mut tracker = PtyStreamTracker::new("/home/kali".into(), "fish".into(), 65_536);

        // Run `ls`, then run an alt-screen TUI that sends `CSI 2 J` — normal scrollback must survive.
        let before_clear = concat!(
            "\x1b]133;A\x07kali> \x1b]133;B\x07ls\r\n",
            "\x1b]133;C\x07old_file.txt\r\n\x1b]133;D;0\x07",
            "\x1b[?1049h\x1b[2Jinside_tui\x1b[?1049l",
        );
        tracker.feed_output(before_clear.as_bytes());
        let (_, raw_after_tui) = tracker.scrollback_snapshot_raw();
        assert!(
            raw_after_tui.contains("old_file.txt"),
            "CSI 2 J inside alt-screen must not wipe normal scrollback"
        );

        // Now user runs `clear` in normal screen: pre-clear output must be wiped, leaving only the
        // post-clear idle prompt (which trims to empty on restore).
        let clear_stream = concat!(
            "\x1b]133;A\x07kali> \x1b]133;B\x07clear\r\n",
            "\x1b]633;E;clear\x07\x1b]133;C\x07",
            "\x1b[H\x1b[2J\x1b[3J",
            "\x1b]133;D;0\x07\x1b]7;file://kali/home/dev\x07\x1b[30m\x1b(B\x1b[m\r",
            "\x1b]133;A\x07kali> \x1b]133;B\x07(base)",
        );
        tracker.feed_output(clear_stream.as_bytes());
        let (_, after_clear) = tracker.scrollback_snapshot_raw();
        assert!(
            !after_clear.contains("old_file.txt"),
            "clear must wipe prior scrollback: {after_clear:?}"
        );
        assert_eq!(
            trim_trailing_empty_prompt(&after_clear),
            "",
            "cleared terminal should restore cleanly to an empty prompt"
        );

        // User runs `pwd` after `clear`: only `pwd` appears in the persisted scrollback.
        let after_pwd_stream = concat!(
            "pwd\r\n\x1b]633;E;pwd\x07\x1b]133;C\x07/home/kali\r\n",
            "\x1b]133;D;0\x07\x1b]133;A\x07kali> \x1b]133;B\x07(base)",
        );
        tracker.feed_output(after_pwd_stream.as_bytes());
        let (_, after_pwd) = tracker.scrollback_snapshot_raw();
        assert!(after_pwd.contains("/home/kali"));
        assert!(!after_pwd.contains("old_file.txt"));

        // `ESC c` (`reset`) also clears normal scrollback cleanly.
        tracker.feed_output(b"\x1bc\x1b]133;A\x07kali> \x1b]133;B\x07");
        let (_, after_reset) = tracker.scrollback_snapshot_raw();
        assert!(!after_reset.contains("/home/kali"));
        assert_eq!(trim_trailing_empty_prompt(&after_reset), "");
    }

    #[test]
    fn tracker_caps_single_line_bytes_and_total_scrollback_byte_budget() {
        let mut tracker = PtyStreamTracker::new("/tmp".into(), "sh".into(), 65_536);

        // 1. A single 40 KiB line with multi-byte UTF-8 characters must be truncated safely at <= 16 KiB.
        let huge_line = "é".repeat(25_000); // 50,000 bytes without a newline
        tracker.feed_output(huge_line.as_bytes());
        tracker.feed_output(b"\n");
        let lines = tracker.scrollback_lines();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].len() <= SCROLLBACK_MAX_LINE_BYTES);
        assert!(lines[0].len() >= SCROLLBACK_MAX_LINE_BYTES - 4);

        // 2. Feeding > 10 MiB across many lines must evict old lines so total stays <= 8 MiB.
        let chunk_line = format!("{}\n", "A".repeat(SCROLLBACK_MAX_LINE_BYTES));
        for _ in 0..700 {
            tracker.feed_output(chunk_line.as_bytes());
        }
        assert!(
            tracker.scrollback_total_bytes() <= SCROLLBACK_MAX_TOTAL_BYTES,
            "scrollback total bytes {} exceeded budget {}",
            tracker.scrollback_total_bytes(),
            SCROLLBACK_MAX_TOTAL_BYTES
        );
    }

    #[test]
    fn ignored_leading_space_command_emits_foreground_activity_without_logging_secret() {
        let mut tracker = PtyStreamTracker::new("/tmp".into(), "fish".into(), 65_536);
        let start_events = tracker.feed_output(
            b"\x1b]133;A\x07> \x1b]133;B\x07\x1b]633;E;%20agy%20-r%20secret-id\x07\x1b]133;C\x07",
        );
        assert!(
            !start_events
                .iter()
                .any(|e| matches!(e, PaneSemanticEvent::CommandStarted { .. })),
            "leading-space command must not be logged via CommandStarted"
        );
        assert!(
            start_events.contains(&PaneSemanticEvent::ForegroundActivityChanged(Some(
                "running".to_string()
            ))),
            "leading-space command must still emit ForegroundActivityChanged(Some) for active indicator: {start_events:?}"
        );

        let end_events = tracker.feed_output(b"\x1b]133;D;0\x07");
        assert!(
            end_events.contains(&PaneSemanticEvent::ForegroundActivityChanged(None)),
            "finishing a leading-space command must clear ForegroundActivityChanged: {end_events:?}"
        );
    }

    #[test]
    fn conpty_startup_dsr_filter_handles_exact_split_embedded_and_later_passthrough() {
        // 1. Exact startup DSR chunk is stripped and triggers CPR reply once.
        let mut filter = ConPtyStartupDsrFilter::new();
        assert_eq!(filter.process(b"\x1b[6n"), (Vec::new(), true));
        assert!(!filter.is_pending());
        // Later DSR from an interactive TUI passes straight through untouched.
        assert_eq!(filter.process(b"\x1b[6n"), (b"\x1b[6n".to_vec(), false));

        // 2. Startup DSR split across reads + trailing prompt bytes.
        let mut split = ConPtyStartupDsrFilter::new();
        assert_eq!(
            split.process(b"\x1b[?25l\x1b["),
            (b"\x1b[?25l".to_vec(), false)
        );
        assert_eq!(split.process(b"6nPS C:\\> "), (b"PS C:\\> ".to_vec(), true));
        assert!(!split.is_pending());

        // 3. Auto-disables after 256 bytes if a shell never emits a startup DSR.
        let mut no_dsr = ConPtyStartupDsrFilter::new();
        let banner = vec![b'A'; 300];
        assert_eq!(no_dsr.process(&banner), (banner, false));
        assert!(!no_dsr.is_pending());
        assert_eq!(no_dsr.process(b"\x1b[6n"), (b"\x1b[6n".to_vec(), false));
    }

    #[test]
    fn tracker_deduplicates_equivalent_windows_cwds_and_normalizes_shell_titles() {
        let mut tracker = PtyStreamTracker::new(
            r"C:\Users\Alice\OneDrive\Desktop\Test\".into(),
            "shell".into(),
            65_536,
        );
        assert_eq!(tracker.cwd(), r"C:\Users\Alice\OneDrive\Desktop\Test");

        // PowerShell OSC 7 emits forward slashes without trailing slash — must NOT emit duplicate CwdChanged.
        let evs = tracker.feed_output(
            b"\x1b]7;file:///C:/Users/Alice/OneDrive/Desktop/Test\x07\x1b]0;C:\\windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\x07",
        );
        assert!(
            !evs.iter()
                .any(|e| matches!(e, PaneSemanticEvent::CwdChanged(_))),
            "equivalent Windows CWD with different slashes must not fire CwdChanged: {evs:?}"
        );
        assert!(
            evs.contains(&PaneSemanticEvent::TitleChanged("PowerShell".to_string())),
            "raw Windows PowerShell exe path title should normalize to PowerShell: {evs:?}"
        );

        // Moving to a genuinely different Windows directory DOES emit normalized CwdChanged.
        let evs2 = tracker.feed_output(b"\x1b]7;file:///c:/Users/Alice/Projects/\x07");
        assert!(
            evs2.contains(&PaneSemanticEvent::CwdChanged(
                r"C:\Users\Alice\Projects".to_string()
            )),
            "expected normalized Windows CwdChanged, got {evs2:?}"
        );
    }
}
