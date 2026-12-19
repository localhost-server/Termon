use std::path::{Path, PathBuf};
use sysinfo::{Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use thiserror::Error;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// Errors returned while inspecting or terminating child processes for a terminal pane.
#[derive(Debug, Error)]
pub enum ProcessInspectError {
    #[error("OS process operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("process inspection error: {0}")]
    Platform(String),
}

/// Snapshot of a shell process and any foreground or same-session background jobs it owns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessSnapshot {
    pub cwd: Option<PathBuf>,
    pub has_active_jobs: bool,
    pub fg_pid: Option<u32>,
    pub fg_cmd: Option<String>,
    pub fg_argv: Vec<String>,
    pub same_session_pgrps: Vec<i32>,
}

/// Inspect the shell process `shell_pid` and optional PTY foreground process group `tty_fg_pgrp`.
pub fn inspect_shell_process(shell_pid: u32, tty_fg_pgrp: Option<i32>) -> ProcessSnapshot {
    #[cfg(target_os = "linux")]
    {
        linux::inspect_shell_process(shell_pid, tty_fg_pgrp)
    }
    #[cfg(target_os = "macos")]
    {
        macos::inspect_shell_process(shell_pid, tty_fg_pgrp)
    }
    #[cfg(target_os = "windows")]
    {
        windows::inspect_shell_process(shell_pid, tty_fg_pgrp)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (shell_pid, tty_fg_pgrp);
        ProcessSnapshot::default()
    }
}

/// Return process group IDs belonging to the same session as `shell_pid` (excluding detached `setsid`
/// processes and the shell itself when idle).
pub fn same_session_pgrps(shell_pid: u32) -> Vec<i32> {
    #[cfg(target_os = "linux")]
    {
        linux::same_session_pgrps(shell_pid)
    }
    #[cfg(target_os = "macos")]
    {
        macos::same_session_pgrps(shell_pid)
    }
    #[cfg(target_os = "windows")]
    {
        windows::same_session_pgrps(shell_pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = shell_pid;
        Vec::new()
    }
}

/// Terminate all same-session jobs owned by `shell_pid` without disturbing detached processes.
pub fn terminate_session_jobs(shell_pid: u32) -> Result<(), ProcessInspectError> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        terminate_unix_session_pgrps(shell_pid, same_session_pgrps)
    }
    #[cfg(target_os = "windows")]
    {
        windows::terminate_session_jobs(shell_pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = shell_pid;
        Ok(())
    }
}

/// Return `true` if any running OS process matches `cmd_name` (cross-platform via `sysinfo`).
pub fn is_command_running(cmd_name: &str) -> bool {
    let target = normalize_command_name(cmd_name);
    if target.is_empty() {
        return false;
    }

    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet),
    );

    sys.processes()
        .values()
        .any(|proc_info| matches_process_name(proc_info, &target))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn terminate_unix_session_pgrps(
    shell_pid: u32,
    get_pgrps: fn(u32) -> Vec<i32>,
) -> Result<(), ProcessInspectError> {
    use nix::errno::Errno;
    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::{getpgrp, Pid};
    use std::time::Duration;

    fn signal_pgrp(pgid: i32, sig: Signal) -> Result<(), ProcessInspectError> {
        match killpg(Pid::from_raw(pgid), sig) {
            Ok(()) | Err(Errno::ESRCH) => Ok(()),
            Err(err) => Err(ProcessInspectError::Io(std::io::Error::from_raw_os_error(
                err as i32,
            ))),
        }
    }

    let initial_pgrps = get_pgrps(shell_pid);
    if initial_pgrps.is_empty() {
        return Ok(());
    }

    let current_pgrp = getpgrp().as_raw();
    let targets: Vec<i32> = initial_pgrps
        .into_iter()
        .filter(|&pg| pg > 1 && pg != current_pgrp)
        .collect();
    if targets.is_empty() {
        return Ok(());
    }

    for &pg in &targets {
        signal_pgrp(pg, Signal::SIGHUP)?;
        // POSIX: wake stopped (T) jobs so they can receive SIGHUP/SIGTERM instead of staying
        // frozen as orphans holding TTY/conversation locks.
        let _ = signal_pgrp(pg, Signal::SIGCONT);
    }

    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(15));
        let remaining = get_pgrps(shell_pid);
        if !targets.iter().any(|pg| remaining.contains(pg)) {
            return Ok(());
        }
    }

    let remaining = get_pgrps(shell_pid);
    let mut sent_term = false;
    for &pg in &targets {
        if remaining.contains(&pg) {
            signal_pgrp(pg, Signal::SIGTERM)?;
            let _ = signal_pgrp(pg, Signal::SIGCONT);
            sent_term = true;
        }
    }

    if sent_term {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(15));
            let still_alive = get_pgrps(shell_pid);
            if !targets.iter().any(|pg| still_alive.contains(pg)) {
                return Ok(());
            }
        }
        let still_alive = get_pgrps(shell_pid);
        for &pg in &targets {
            if still_alive.contains(&pg) {
                let _ = signal_pgrp(pg, Signal::SIGKILL);
            }
        }
    }

    Ok(())
}

pub(crate) fn resolve_fg_command_and_argv(
    argv: Vec<String>,
    fallback_name: &str,
) -> (Option<String>, Vec<String>) {
    // Unwrap script interpreters (e.g. `node /usr/local/bin/codex ...`, `python3 /usr/bin/aider`,
    // or `#!/bin/sh` CLI shims) so Smart Resume sees the actual CLI command instead of `node`/`sh`.
    if argv.len() >= 2 {
        let interp = normalize_command_name(&argv[0]).to_ascii_lowercase();
        let is_interpreter = matches!(
            interp.as_str(),
            "sh" | "bash"
                | "dash"
                | "zsh"
                | "node"
                | "nodejs"
                | "bun"
                | "deno"
                | "python"
                | "python3"
        );
        if is_interpreter && !argv[1].starts_with('-') {
            let script_name = normalize_command_name(&argv[1]);
            let fallback_norm = normalize_command_name(fallback_name);
            let script_lower = script_name.to_ascii_lowercase();
            let is_known_cli = matches!(
                script_lower.as_str(),
                "claude"
                    | "agy"
                    | "codex"
                    | "gemini"
                    | "opencode"
                    | "aider"
                    | "goose"
                    | "amp"
                    | "kiro"
                    | "cline"
                    | "docker"
                    | "podman"
                    | "tmux"
                    | "screen"
            );
            if !script_name.is_empty()
                && (is_known_cli
                    || (!fallback_norm.is_empty()
                        && script_name.eq_ignore_ascii_case(&fallback_norm)))
            {
                let mut unwrapped = Vec::with_capacity(argv.len() - 1);
                unwrapped.push(script_name.clone());
                unwrapped.extend_from_slice(&argv[2..]);
                return (Some(script_name), unwrapped);
            }
        }
    }

    let cmd = argv
        .first()
        .map(|s| normalize_command_name(s))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let c = normalize_command_name(fallback_name);
            (!c.is_empty()).then_some(c)
        });
    let final_argv = if argv.is_empty() {
        cmd.iter().cloned().collect()
    } else {
        argv
    };
    (cmd, final_argv)
}

fn matches_process_name(proc_info: &Process, target: &str) -> bool {
    let proc_name = normalize_command_name(&proc_info.name().to_string_lossy());
    if command_names_equal(&proc_name, target) {
        return true;
    }

    if let Some(exe_name) = proc_info.exe().and_then(Path::file_name) {
        let normalized_exe = normalize_command_name(&exe_name.to_string_lossy());
        if command_names_equal(&normalized_exe, target) {
            return true;
        }
    }

    if let Some(argv0) = proc_info.cmd().first() {
        let normalized_argv0 = normalize_command_name(&argv0.to_string_lossy());
        if command_names_equal(&normalized_argv0, target) {
            return true;
        }
    }

    false
}

fn command_names_equal(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a.eq_ignore_ascii_case(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

pub(crate) fn normalize_command_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    strip_exe_suffix(base).to_string()
}

fn strip_exe_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        &name[..bytes.len() - 4]
    } else {
        name
    }
}
