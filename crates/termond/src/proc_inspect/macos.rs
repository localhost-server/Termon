use super::{resolve_fg_command_and_argv, ProcessSnapshot};
use nix::unistd::{getpgid, getsid, Pid};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use sysinfo::{ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind};

#[derive(Debug, Clone)]
struct MacProcInfo {
    pid: i32,
    pgrp: i32,
    sid: i32,
    ppid: Option<i32>,
    name: String,
    argv: Vec<String>,
    cwd: Option<PathBuf>,
}

pub(super) fn inspect_shell_process(shell_pid: u32, tty_fg_pgrp: Option<i32>) -> ProcessSnapshot {
    let Some((shell_info, session_procs)) = collect_session_procs(shell_pid) else {
        return ProcessSnapshot::default();
    };

    let pgrps = extract_pgrps(&session_procs);
    let fg_proc = tty_fg_pgrp
        .filter(|&fg_pg| fg_pg > 0 && fg_pg != shell_info.pgrp)
        .and_then(|fg_pg| {
            session_procs
                .iter()
                .filter(|proc_info| proc_info.pgrp == fg_pg)
                .min_by_key(|proc_info| (proc_info.ppid != Some(shell_info.pid), proc_info.pid))
        });

    let (fg_pid, fg_cmd, fg_argv) = match fg_proc {
        Some(proc_info) => {
            let (cmd, final_argv) =
                resolve_fg_command_and_argv(proc_info.argv.clone(), &proc_info.name);
            (Some(proc_info.pid as u32), cmd, final_argv)
        }
        None => (None, None, Vec::new()),
    };

    let cwd = fg_proc
        .and_then(|p| p.cwd.clone())
        .or_else(|| shell_info.cwd.clone());
    let has_active_jobs = fg_pid.is_some() || !pgrps.is_empty();

    ProcessSnapshot {
        cwd,
        has_active_jobs,
        fg_pid,
        fg_cmd,
        fg_argv,
        same_session_pgrps: pgrps,
    }
}

pub(super) fn same_session_pgrps(shell_pid: u32) -> Vec<i32> {
    match collect_session_procs(shell_pid) {
        Some((_, session_procs)) => extract_pgrps(&session_procs),
        None => Vec::new(),
    }
}

fn extract_pgrps(procs: &[MacProcInfo]) -> Vec<i32> {
    let mut set = BTreeSet::new();
    for proc_info in procs {
        if proc_info.pgrp > 1 {
            set.insert(proc_info.pgrp);
        }
    }
    set.into_iter().collect()
}

fn collect_session_procs(shell_pid: u32) -> Option<(MacProcInfo, Vec<MacProcInfo>)> {
    let shell_raw_pid = Pid::from_raw(shell_pid as i32);
    let shell_sid = getsid(Some(shell_raw_pid)).ok()?.as_raw();
    let shell_pgrp = getpgid(Some(shell_raw_pid)).ok()?.as_raw();

    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always),
    );

    let shell_sys_proc = sys.process(sysinfo::Pid::from_u32(shell_pid))?;
    if shell_sys_proc.status() == ProcessStatus::Zombie {
        return None;
    }
    let shell_info = MacProcInfo {
        pid: shell_pid as i32,
        pgrp: shell_pgrp,
        sid: shell_sid,
        ppid: shell_sys_proc.parent().map(|p| p.as_u32() as i32),
        name: shell_sys_proc.name().to_string_lossy().into_owned(),
        argv: shell_sys_proc
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect(),
        cwd: shell_sys_proc.cwd().map(|p| p.to_path_buf()),
    };

    let mut all_procs = Vec::new();
    for (pid, proc_entry) in sys.processes() {
        if proc_entry.status() == ProcessStatus::Zombie {
            continue;
        }
        let pid_i32 = pid.as_u32() as i32;
        if pid_i32 == shell_info.pid {
            continue;
        }
        let raw_pid = Pid::from_raw(pid_i32);
        let Ok(sid) = getsid(Some(raw_pid)) else {
            continue;
        };
        if sid.as_raw() != shell_sid {
            continue;
        }
        let Ok(pgrp) = getpgid(Some(raw_pid)) else {
            continue;
        };
        all_procs.push(MacProcInfo {
            pid: pid_i32,
            pgrp: pgrp.as_raw(),
            sid: sid.as_raw(),
            ppid: proc_entry.parent().map(|p| p.as_u32() as i32),
            name: proc_entry.name().to_string_lossy().into_owned(),
            argv: proc_entry
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect(),
            cwd: proc_entry.cwd().map(|p| p.to_path_buf()),
        });
    }

    let session_procs = if shell_info.sid == shell_info.pid {
        all_procs
    } else {
        let mut by_parent: HashMap<i32, Vec<MacProcInfo>> = HashMap::new();
        for proc_info in all_procs {
            if let Some(ppid) = proc_info.ppid {
                by_parent.entry(ppid).or_default().push(proc_info);
            }
        }
        let mut out = Vec::new();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        queue.push_back(shell_info.pid);
        visited.insert(shell_info.pid);
        while let Some(parent_pid) = queue.pop_front() {
            if let Some(children) = by_parent.get(&parent_pid) {
                for child in children {
                    if child.sid == shell_sid && visited.insert(child.pid) {
                        queue.push_back(child.pid);
                        out.push(child.clone());
                    }
                }
            }
        }
        out
    };

    Some((shell_info, session_procs))
}
