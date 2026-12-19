use super::{resolve_fg_command_and_argv, ProcessInspectError, ProcessSnapshot};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

pub(super) fn inspect_shell_process(shell_pid: u32, _tty_fg_pgrp: Option<i32>) -> ProcessSnapshot {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always),
    );

    let Some(shell_proc) = sys.process(Pid::from_u32(shell_pid)) else {
        return ProcessSnapshot::default();
    };

    let descendants = collect_descendant_pids(&sys, shell_pid);
    // Filter out Windows ConPTY console host helpers (`conhost.exe`, `OpenConsole.exe`) so idle
    // PowerShell / cmd tabs are not falsely flagged as running an active user foreground job.
    let user_descendants: Vec<(u32, Option<u32>)> = descendants
        .iter()
        .copied()
        .filter_map(|pid| {
            let proc_info = sys.process(Pid::from_u32(pid))?;
            if is_windows_console_helper(&proc_info.name().to_string_lossy()) {
                return None;
            }
            Some((pid, proc_info.parent().map(Pid::as_u32)))
        })
        .collect();
    let fg_proc =
        select_fg_pid(shell_pid, &user_descendants).and_then(|pid| sys.process(Pid::from_u32(pid)));

    let (fg_pid, fg_cmd, fg_argv) = match fg_proc {
        Some(proc_info) => {
            let argv: Vec<String> = proc_info
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
            let fallback_name = proc_info.name().to_string_lossy();
            let (cmd, final_argv) = resolve_fg_command_and_argv(argv, &fallback_name);
            (Some(proc_info.pid().as_u32()), cmd, final_argv)
        }
        None => (None, None, Vec::new()),
    };

    let cwd: Option<PathBuf> = fg_proc
        .and_then(|p| p.cwd().map(PathBuf::from))
        .or_else(|| shell_proc.cwd().map(PathBuf::from));
    let same_session_pgrps: Vec<i32> = user_descendants
        .iter()
        .map(|&(pid, _)| pid as i32)
        .collect();
    let has_active_jobs = !user_descendants.is_empty();

    ProcessSnapshot {
        cwd,
        has_active_jobs,
        fg_pid,
        fg_cmd,
        fg_argv,
        same_session_pgrps,
    }
}

fn is_windows_console_helper(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "conhost.exe" | "conhost" | "openconsole.exe" | "openconsole"
    )
}

/// Select the primary foreground process from BFS-ordered non-helper descendants.
///
/// Prefers a direct child of `shell_pid` (matching `linux.rs` and `macos.rs`), falling back to
/// the shallowest non-helper descendant in BFS order rather than the deepest grandchild (e.g. a
/// Python MCP server spawned by an AI CLI).
fn select_fg_pid(shell_pid: u32, user_descendants: &[(u32, Option<u32>)]) -> Option<u32> {
    user_descendants
        .iter()
        .enumerate()
        .min_by_key(|&(bfs_idx, &(pid, parent))| (parent != Some(shell_pid), bfs_idx, pid))
        .map(|(_, &(pid, _))| pid)
}

pub(super) fn same_session_pgrps(shell_pid: u32) -> Vec<i32> {
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    collect_descendant_pids(&sys, shell_pid)
        .into_iter()
        .map(|pid| pid as i32)
        .collect()
}

pub(super) fn terminate_session_jobs(shell_pid: u32) -> Result<(), ProcessInspectError> {
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());

    let descendants = collect_descendant_pids(&sys, shell_pid);
    // Terminate leaf descendants first, keeping any detached processes outside the ConPTY child
    // tree untouched.
    for pid in descendants.into_iter().rev() {
        if let Some(proc_info) = sys.process(Pid::from_u32(pid)) {
            if proc_info.kill_with(Signal::Term).is_none() {
                let _ = proc_info.kill();
            }
        }
    }
    Ok(())
}

fn collect_descendant_pids(sys: &System, root_pid: u32) -> Vec<u32> {
    let mut by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, proc_info) in sys.processes() {
        if let Some(parent) = proc_info.parent() {
            by_parent
                .entry(parent.as_u32())
                .or_default()
                .push(pid.as_u32());
        }
    }
    for children in by_parent.values_mut() {
        children.sort_unstable();
    }

    let mut out = Vec::new();
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back(root_pid);
    visited.insert(root_pid);

    while let Some(parent) = queue.pop_front() {
        if let Some(children) = by_parent.get(&parent) {
            for &child in children {
                if visited.insert(child) {
                    queue.push_back(child);
                    out.push(child);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_fg_pid_prefers_direct_shell_child_over_deep_grandchild_subprocesses() {
        // Tree: shell (100) -> cli.exe (200) -> python.exe MCP server (50, recycled smaller PID)
        let shell_pid = 100;
        let bfs_user_descendants = vec![(200, Some(100)), (50, Some(200))];
        assert_eq!(select_fg_pid(shell_pid, &bfs_user_descendants), Some(200));

        // Tree when console helper sits above cli.exe: shell (100) -> [conhost 120 filtered] -> cli.exe (200) -> helper.exe (50)
        let fallback_descendants = vec![(200, Some(120)), (50, Some(200))];
        assert_eq!(select_fg_pid(shell_pid, &fallback_descendants), Some(200));

        // Idle shell with only filtered console helpers has no fg_pid.
        assert_eq!(select_fg_pid(shell_pid, &[]), None);
        assert!(is_windows_console_helper("conhost.exe"));
        assert!(is_windows_console_helper("OpenConsole.exe"));
        assert!(!is_windows_console_helper("agy.exe"));
    }
}
