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
    let user_descendants: Vec<u32> = descendants
        .iter()
        .copied()
        .filter(|&pid| {
            sys.process(Pid::from_u32(pid))
                .is_some_and(|p| !is_windows_console_helper(&p.name().to_string_lossy()))
        })
        .collect();
    let fg_proc = user_descendants
        .iter()
        .rev()
        .find_map(|&pid| sys.process(Pid::from_u32(pid)));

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
    let same_session_pgrps: Vec<i32> = user_descendants.iter().map(|&pid| pid as i32).collect();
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
