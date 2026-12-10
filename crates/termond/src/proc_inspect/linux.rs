use super::{resolve_fg_command_and_argv, ProcessSnapshot};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;

#[derive(Debug, Clone)]
struct LinuxProcStat {
    pid: i32,
    comm: String,
    state: char,
    ppid: i32,
    pgrp: i32,
    sid: i32,
    tpgid: i32,
}

pub(super) fn inspect_shell_process(shell_pid: u32, tty_fg_pgrp: Option<i32>) -> ProcessSnapshot {
    let Some((shell_stat, session_procs)) = collect_session_procs(shell_pid) else {
        return ProcessSnapshot::default();
    };

    let pgrps = extract_pgrps(&session_procs);
    let effective_fg_pgrp = tty_fg_pgrp
        .filter(|&p| p > 0)
        .or_else(|| (shell_stat.tpgid > 0).then_some(shell_stat.tpgid));

    let fg_proc = effective_fg_pgrp
        .filter(|&fg_pg| fg_pg != shell_stat.pgrp)
        .and_then(|fg_pg| {
            session_procs
                .iter()
                .filter(|proc_stat| proc_stat.pgrp == fg_pg)
                .min_by_key(|proc_stat| (proc_stat.ppid != shell_stat.pid, proc_stat.pid))
        });

    let (fg_pid, fg_cmd, fg_argv) = match fg_proc {
        Some(proc_stat) => {
            let pid_u32 = proc_stat.pid as u32;
            let argv = read_proc_cmdline(pid_u32);
            let (cmd, final_argv) = resolve_fg_command_and_argv(argv, &proc_stat.comm);
            (Some(pid_u32), cmd, final_argv)
        }
        None => (None, None, Vec::new()),
    };

    let cwd = fg_pid
        .and_then(read_proc_cwd)
        .or_else(|| read_proc_cwd(shell_pid));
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

fn extract_pgrps(procs: &[LinuxProcStat]) -> Vec<i32> {
    let mut set = BTreeSet::new();
    for proc_stat in procs {
        if proc_stat.pgrp > 1 {
            set.insert(proc_stat.pgrp);
        }
    }
    set.into_iter().collect()
}

fn collect_session_procs(shell_pid: u32) -> Option<(LinuxProcStat, Vec<LinuxProcStat>)> {
    let shell_stat = read_proc_stat(shell_pid)?;
    if shell_stat.state == 'Z' {
        return None;
    }

    let mut all_procs = Vec::new();
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name_str.parse::<u32>() else {
            continue;
        };
        let Some(stat) = read_proc_stat(pid) else {
            continue;
        };
        if stat.state != 'Z' {
            all_procs.push(stat);
        }
    }

    let session_procs = if shell_stat.sid == shell_stat.pid {
        // Real PTY (and setsid) shell: every non-shell process in `sid == shell_sid` belongs to
        // this terminal tab's session, including reparented non-setsid grandchildren.
        all_procs
            .into_iter()
            .filter(|p| p.pid != shell_stat.pid && p.sid == shell_stat.sid)
            .collect()
    } else {
        // Fallback if shell was spawned without setsid: walk descendants keeping matching `sid`
        // so unrelated desktop processes sharing the caller's session are never touched.
        let mut by_parent: HashMap<i32, Vec<LinuxProcStat>> = HashMap::new();
        for proc_stat in all_procs {
            by_parent.entry(proc_stat.ppid).or_default().push(proc_stat);
        }
        let mut out = Vec::new();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        queue.push_back(shell_stat.pid);
        visited.insert(shell_stat.pid);
        while let Some(parent_pid) = queue.pop_front() {
            if let Some(children) = by_parent.get(&parent_pid) {
                for child in children {
                    if child.sid == shell_stat.sid && visited.insert(child.pid) {
                        queue.push_back(child.pid);
                        out.push(child.clone());
                    }
                }
            }
        }
        out
    };

    Some((shell_stat, session_procs))
}

fn read_proc_stat(pid: u32) -> Option<LinuxProcStat> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat(&raw)
}

fn parse_proc_stat(raw: &str) -> Option<LinuxProcStat> {
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    if close <= open {
        return None;
    }

    let pid = raw[..open].trim().parse::<i32>().ok()?;
    let comm = raw[open + 1..close].to_string();
    let rest: Vec<&str> = raw[close + 1..].split_whitespace().collect();
    if rest.len() < 6 {
        return None;
    }

    let state = rest[0].chars().next()?;
    let ppid = rest[1].parse::<i32>().ok()?;
    let pgrp = rest[2].parse::<i32>().ok()?;
    let sid = rest[3].parse::<i32>().ok()?;
    let _tty_nr = rest[4].parse::<i32>().ok()?;
    let tpgid = rest[5].parse::<i32>().ok()?;

    Some(LinuxProcStat {
        pid,
        comm,
        state,
        ppid,
        pgrp,
        sid,
        tpgid,
    })
}

fn read_proc_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

fn read_proc_cmdline(pid: u32) -> Vec<String> {
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_proc_stat;

    #[test]
    fn parse_proc_stat_handles_spaces_and_nested_parens_in_comm() {
        let line = "4242 (Web (Content) Helper) S 100 4242 100 34816 999 0 0";
        let parsed = parse_proc_stat(line).expect("parse stat");
        assert_eq!(parsed.pid, 4242);
        assert_eq!(parsed.comm, "Web (Content) Helper");
        assert_eq!(parsed.state, 'S');
        assert_eq!(parsed.ppid, 100);
        assert_eq!(parsed.pgrp, 4242);
        assert_eq!(parsed.sid, 100);
        assert_eq!(parsed.tpgid, 999);
    }
}
