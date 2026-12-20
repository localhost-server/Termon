use crate::config::SmartResumeRule;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// An external AI CLI conversation (`agy` or `claude`) linked to a Termon pane.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LinkedAiConversation {
    Agy { conversation_id: String },
    Claude { cwd: String, session_id: String },
}

/// Classification of how a closed session's foreground process can be resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeKind {
    /// Process exited or detached with the tab and can be relaunched with a shell command.
    Relaunch,
    /// Process (such as an attached GUI app) is already running independently.
    AlreadyRunning,
}

/// Actionable Smart Resume recommendation derived from a tab's last foreground command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeSuggestion {
    /// Normalized foreground command name.
    pub command: String,
    /// Command line presented for 1-click resume.
    pub suggested_command: String,
    /// Whether the suggestion relaunches a command or refers to an already-running process.
    pub kind: ResumeKind,
}

/// Enrich a captured foreground `argv` with an exact conversation/session ID when running `agy`
/// or `claude` without an explicit `--resume` / `--conversation` / `-r` flag.
pub fn enrich_resume_argv_for_cwd(cmd: &str, argv: &[String], cwd: &str) -> Vec<String> {
    let raw_cmd = match cmd.trim() {
        "" => argv.first().map(|s| s.trim()).unwrap_or(""),
        non_empty => non_empty,
    };
    let mut out = if argv.is_empty() {
        if raw_cmd.is_empty() {
            return Vec::new();
        }
        vec![raw_cmd.to_string()]
    } else {
        argv.to_vec()
    };

    let base_no_ext = strip_exe_suffix(command_basename(raw_cmd));
    if base_no_ext == "agy" && !has_any_flag(&out, &["--resume", "--conversation", "-r", "--chat"])
    {
        if let Some(conv_id) = detect_agy_conversation_id_for_cwd(cwd) {
            out.retain(|arg| arg != "--continue" && arg != "-c");
            out.push("--resume".to_string());
            out.push(conv_id);
        }
    } else if base_no_ext == "claude" && !has_any_flag(&out, &["--resume", "-r"]) {
        if let Some(session_id) = detect_claude_session_id_for_cwd(cwd) {
            out.retain(|arg| arg != "--continue" && arg != "-c");
            out.push("--resume".to_string());
            out.push(session_id);
        }
    }

    out
}

/// Detect the most recently modified top-level `agy` conversation ID for `cwd` from
/// `~/.gemini/antigravity-cli/conversation_summaries.db` (read-only).
pub fn detect_agy_conversation_id_for_cwd(cwd: &str) -> Option<String> {
    let home = dirs::home_dir()?;
    let db_path = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("conversation_summaries.db");
    detect_agy_conversation_id_from_db(&db_path, cwd)
}

/// Query an `agy` `conversation_summaries.db` SQLite database (read-only) for the most recent
/// top-level conversation matching `cwd`.
pub fn detect_agy_conversation_id_from_db(db_path: &Path, cwd: &str) -> Option<String> {
    if !db_path.is_file() || cwd.trim().is_empty() {
        return None;
    }
    let target_norm = normalize_compare_path(cwd);
    let target_canon = std::fs::canonicalize(cwd)
        .ok()
        .map(|p| normalize_compare_path(&p.to_string_lossy()));

    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(200));

    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, workspace_uris \
             FROM conversation_summaries \
             WHERE parent_conversation_id = '' \
             ORDER BY last_modified_time DESC \
             LIMIT 200",
        )
        .ok()?;

    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?;

    for row in rows.flatten() {
        let (conv_id, uris_json) = row;
        if !is_safe_conversation_id(&conv_id) {
            continue;
        }
        let Ok(uris) = serde_json::from_str::<Vec<String>>(&uris_json) else {
            continue;
        };
        for uri in uris {
            let Some(uri_path) = file_uri_to_path(&uri) else {
                continue;
            };
            let candidate_norm = normalize_compare_path(&uri_path);
            if candidate_norm == target_norm
                || target_canon
                    .as_deref()
                    .is_some_and(|canon| canon == candidate_norm)
            {
                return Some(conv_id);
            }
            if let Some(ref canon) = target_canon {
                if let Ok(cand_canon) = std::fs::canonicalize(&uri_path) {
                    if normalize_compare_path(&cand_canon.to_string_lossy()) == *canon {
                        return Some(conv_id);
                    }
                }
            }
        }
    }

    None
}

/// Detect the most recently modified Claude Code session UUID for `cwd` under
/// `~/.claude/projects/<encoded-cwd>/<uuid>.jsonl`.
pub fn detect_claude_session_id_for_cwd(cwd: &str) -> Option<String> {
    let home = dirs::home_dir()?;
    let projects_dir = home.join(".claude").join("projects");
    detect_claude_session_id_in_dir(&projects_dir, cwd)
}

/// Inspect a Claude projects root directory for the most recent `<uuid>.jsonl` matching `cwd`.
pub fn detect_claude_session_id_in_dir(projects_dir: &Path, cwd: &str) -> Option<String> {
    if !projects_dir.is_dir() || cwd.trim().is_empty() {
        return None;
    }
    let normalized = normalize_compare_path(cwd);
    let encoded: String = normalized
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '.' | ' ') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let project_dir: PathBuf = projects_dir.join(encoded);
    if !project_dir.is_dir() {
        return None;
    }

    let mut newest: Option<(std::time::SystemTime, String)> = None;
    for entry in std::fs::read_dir(&project_dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_uuid_like(stem) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if newest.as_ref().is_none_or(|(prev, _)| modified > *prev) {
            newest = Some((modified, stem.to_string()));
        }
    }
    newest.map(|(_, id)| id)
}

/// Return all top-level `agy` conversation IDs currently stored for `cwd`.
pub fn list_agy_conversation_ids_for_cwd(cwd: &str) -> HashSet<String> {
    let Some(home) = dirs::home_dir() else {
        return HashSet::new();
    };
    let db_path = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("conversation_summaries.db");
    list_agy_conversation_ids_from_db(&db_path, cwd)
}

/// Return all top-level `agy` conversation IDs matching `cwd` from a given `conversation_summaries.db`.
pub fn list_agy_conversation_ids_from_db(db_path: &Path, cwd: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    if !db_path.is_file() || cwd.trim().is_empty() {
        return ids;
    }
    let target_norm = normalize_compare_path(cwd);
    let target_canon = std::fs::canonicalize(cwd)
        .ok()
        .map(|p| normalize_compare_path(&p.to_string_lossy()));

    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return ids;
    };
    let _ = conn.busy_timeout(Duration::from_millis(200));

    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, workspace_uris \
         FROM conversation_summaries \
         WHERE parent_conversation_id = '' \
         ORDER BY last_modified_time DESC \
         LIMIT 200",
    ) else {
        return ids;
    };

    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return ids;
    };

    for (conv_id, uris_json) in rows.flatten() {
        if !is_safe_conversation_id(&conv_id) {
            continue;
        }
        let Ok(uris) = serde_json::from_str::<Vec<String>>(&uris_json) else {
            continue;
        };
        for uri in uris {
            let Some(uri_path) = file_uri_to_path(&uri) else {
                continue;
            };
            let candidate_norm = normalize_compare_path(&uri_path);
            let matches = candidate_norm == target_norm
                || target_canon
                    .as_deref()
                    .is_some_and(|canon| canon == candidate_norm)
                || target_canon.as_deref().is_some_and(|canon| {
                    std::fs::canonicalize(&uri_path)
                        .ok()
                        .is_some_and(|c| normalize_compare_path(&c.to_string_lossy()) == canon)
                });
            if matches {
                ids.insert(conv_id);
                break;
            }
        }
    }
    ids
}

/// Return all Claude Code session UUIDs currently stored for `cwd`.
pub fn list_claude_session_ids_for_cwd(cwd: &str) -> HashSet<String> {
    let Some(home) = dirs::home_dir() else {
        return HashSet::new();
    };
    list_claude_session_ids_in_dir(&home.join(".claude").join("projects"), cwd)
}

/// Return all Claude Code session UUIDs matching `cwd` inside a Claude projects root directory.
pub fn list_claude_session_ids_in_dir(projects_dir: &Path, cwd: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Some(project_dir) = claude_project_dir_for_cwd(projects_dir, cwd) else {
        return ids;
    };
    let Ok(entries) = std::fs::read_dir(&project_dir) else {
        return ids;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if is_uuid_like(stem) {
                ids.insert(stem.to_string());
            }
        }
    }
    ids
}

/// Extract an explicit linked `agy` or `claude` conversation ID from a pane's `last_fg_cmd` /
/// `last_fg_argv` (and `cwd`).
pub fn extract_linked_ai_conversation(
    cmd: Option<&str>,
    argv: Option<&[String]>,
    cwd: &str,
) -> Option<LinkedAiConversation> {
    let args = argv.unwrap_or(&[]);
    let raw_cmd = cmd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| args.first().map(|s| s.trim()).filter(|s| !s.is_empty()))?;
    let base_no_ext = strip_exe_suffix(command_basename(raw_cmd));

    if base_no_ext == "agy" {
        let id = extract_flag_value(args, &["--resume", "--conversation", "-r", "--chat"])?;
        if is_safe_conversation_id(&id) {
            return Some(LinkedAiConversation::Agy {
                conversation_id: id,
            });
        }
    } else if base_no_ext == "claude" {
        let id = extract_flag_value(args, &["--resume", "-r"])?;
        if is_uuid_like(&id) {
            return Some(LinkedAiConversation::Claude {
                cwd: cwd.to_string(),
                session_id: id,
            });
        }
    }
    None
}

/// Permanently delete a linked `agy` conversation (`agy conversations clean -y <id>`) or
/// `claude` session file (`~/.claude/projects/<encoded-cwd>/<uuid>.jsonl`).
pub fn delete_linked_ai_conversation(conv: &LinkedAiConversation) -> Result<bool, String> {
    match conv {
        LinkedAiConversation::Agy { conversation_id } => {
            if !is_safe_conversation_id(conversation_id) {
                return Err("invalid agy conversation id".to_string());
            }
            let agy_bin = find_agy_binary().unwrap_or_else(|| PathBuf::from("agy"));
            let status = std::process::Command::new(agy_bin)
                .args(["conversations", "clean", "-y", conversation_id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|err| format!("failed to run agy conversations clean: {err}"))?;
            Ok(status.success())
        }
        LinkedAiConversation::Claude { cwd, session_id } => {
            let Some(home) = dirs::home_dir() else {
                return Ok(false);
            };
            delete_claude_session_in_dir(&home.join(".claude").join("projects"), cwd, session_id)
        }
    }
}

/// Delete a specific validated Claude Code `<uuid>.jsonl` session (and optional `<uuid>/` dir)
/// inside `projects_dir`.
pub fn delete_claude_session_in_dir(
    projects_dir: &Path,
    cwd: &str,
    session_id: &str,
) -> Result<bool, String> {
    if !is_uuid_like(session_id) {
        return Err("invalid claude session uuid".to_string());
    }
    let Some(project_dir) = claude_project_dir_for_cwd(projects_dir, cwd) else {
        return Ok(false);
    };
    let mut deleted = false;
    let jsonl_path = project_dir.join(format!("{session_id}.jsonl"));
    if jsonl_path.is_file() {
        std::fs::remove_file(&jsonl_path)
            .map_err(|err| format!("failed to remove `{}`: {err}", jsonl_path.display()))?;
        deleted = true;
    }
    let side_dir = project_dir.join(session_id);
    if side_dir.is_dir() {
        std::fs::remove_dir_all(&side_dir)
            .map_err(|err| format!("failed to remove `{}`: {err}", side_dir.display()))?;
        deleted = true;
    }
    Ok(deleted)
}

fn claude_project_dir_for_cwd(projects_dir: &Path, cwd: &str) -> Option<PathBuf> {
    if !projects_dir.is_dir() || cwd.trim().is_empty() {
        return None;
    }
    let normalized = normalize_compare_path(cwd);
    let encoded: String = normalized
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '.' | ' ') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let dir = projects_dir.join(encoded);
    dir.is_dir().then_some(dir)
}

fn extract_flag_value(argv: &[String], flags: &[&str]) -> Option<String> {
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        for flag in flags {
            if arg == *flag {
                if let Some(val) = argv.get(i + 1) {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            } else if let Some(rest) = arg.strip_prefix(flag).and_then(|r| r.strip_prefix('=')) {
                let trimmed = rest.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        i += 1;
    }
    None
}

fn find_agy_binary() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(if cfg!(windows) { "agy.exe" } else { "agy" });
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let local_bin =
            home.join(".local")
                .join("bin")
                .join(if cfg!(windows) { "agy.exe" } else { "agy" });
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }
    None
}

/// Target shell quoting syntax used when formatting Smart Resume command lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellSyntax {
    #[default]
    Posix,
    PowerShell,
    Cmd,
}

impl ShellSyntax {
    /// Infer shell quoting syntax from an executable name or path (e.g. `powershell.exe`,
    /// `pwsh.exe`, `cmd.exe`, `/usr/bin/fish`).
    pub fn from_shell_path(shell: &str) -> Self {
        let base = command_basename(shell.trim());
        let name = strip_exe_suffix(base);
        if name.eq_ignore_ascii_case("powershell") || name.eq_ignore_ascii_case("pwsh") {
            Self::PowerShell
        } else if name.eq_ignore_ascii_case("cmd") {
            Self::Cmd
        } else {
            Self::Posix
        }
    }
}

/// Suggest a 1-click Smart Resume action for `cmd` and its original `argv` using POSIX quoting.
///
/// Checks exact detected AI conversation IDs first, then `custom_rules`, then built-in adapters
/// (`claude`, `agy`), and finally falls back to a generic process entry marked
/// [`ResumeKind::AlreadyRunning`] or [`ResumeKind::Relaunch`].
pub fn suggest_resume(
    cmd: &str,
    argv: &[String],
    already_running: bool,
    custom_rules: &[SmartResumeRule],
) -> Option<ResumeSuggestion> {
    suggest_resume_for_shell(cmd, argv, already_running, custom_rules, ShellSyntax::Posix)
}

/// Suggest a 1-click Smart Resume action formatted for `shell_syntax` (`Posix`, `PowerShell`, or
/// `Cmd`).
pub fn suggest_resume_for_shell(
    cmd: &str,
    argv: &[String],
    already_running: bool,
    custom_rules: &[SmartResumeRule],
    shell_syntax: ShellSyntax,
) -> Option<ResumeSuggestion> {
    let raw_cmd = match cmd.trim() {
        "" => argv.first().map(|s| s.trim()).unwrap_or(""),
        non_empty => non_empty,
    };
    if raw_cmd.is_empty() {
        return None;
    }

    let base = command_basename(raw_cmd);
    let base_no_ext = strip_exe_suffix(base);
    let base_lower = base_no_ext.to_ascii_lowercase();
    let is_multi_instance_cli = matches!(
        base_lower.as_str(),
        "claude"
            | "agy"
            | "codex"
            | "gemini"
            | "opencode"
            | "aider"
            | "goose"
            | "amp"
            | "kiro"
            | "kiro-cli"
            | "cline"
            | "docker"
            | "podman"
            | "tmux"
            | "screen"
            | "wsl"
    );
    let kind = if already_running && !is_multi_instance_cli {
        ResumeKind::AlreadyRunning
    } else {
        ResumeKind::Relaunch
    };

    let preserved = if !argv.is_empty() {
        format_argv_for_shell(argv, shell_syntax)?
    } else {
        if contains_control_char(raw_cmd) {
            return None;
        }
        format_argv_for_shell(&[raw_cmd.to_string()], shell_syntax)?
    };

    // Preserve explicit conversation/session resume flags over generic rules.
    if base_lower == "agy" && has_any_flag(argv, &["--resume", "--conversation", "-r", "--chat"]) {
        return Some(ResumeSuggestion {
            command: "agy".to_string(),
            suggested_command: preserved,
            kind: ResumeKind::Relaunch,
        });
    }
    if base_lower == "claude" && has_any_flag(argv, &["--resume", "-r"]) {
        return Some(ResumeSuggestion {
            command: "claude".to_string(),
            suggested_command: preserved,
            kind: ResumeKind::Relaunch,
        });
    }
    if base_lower == "codex" && has_subcommand(argv, "resume") {
        return Some(ResumeSuggestion {
            command: "codex".to_string(),
            suggested_command: preserved,
            kind: ResumeKind::Relaunch,
        });
    }
    if base_lower == "gemini" && has_any_flag(argv, &["--resume", "-r"]) {
        return Some(ResumeSuggestion {
            command: "gemini".to_string(),
            suggested_command: preserved,
            kind: ResumeKind::Relaunch,
        });
    }
    if base_lower == "opencode" && has_any_flag(argv, &["--session", "-s"]) {
        return Some(ResumeSuggestion {
            command: "opencode".to_string(),
            suggested_command: preserved,
            kind: ResumeKind::Relaunch,
        });
    }
    if base_lower == "kiro-cli" {
        let has_explicit_resume =
            has_any_flag(argv, &["--resume", "-r", "--resume-id", "--resume-picker"]);
        let has_non_chat_subcmd = argv
            .get(1)
            .is_some_and(|arg| !arg.starts_with('-') && arg != "chat");
        let has_utility_flag = has_any_flag(
            argv,
            &[
                "--list-sessions",
                "-l",
                "--delete-session",
                "-d",
                "--list-models",
                "--help",
                "-h",
                "--version",
                "-V",
            ],
        );
        if has_explicit_resume || has_non_chat_subcmd || has_utility_flag {
            return Some(ResumeSuggestion {
                command: "kiro-cli".to_string(),
                suggested_command: preserved,
                kind: ResumeKind::Relaunch,
            });
        }
    }

    for rule in custom_rules {
        let rule_cmd = rule.command.trim();
        let rule_resume = rule.resume_command.trim();
        if rule_cmd.is_empty() || rule_resume.is_empty() || contains_control_char(rule_resume) {
            continue;
        }
        if rule_cmd.eq_ignore_ascii_case(raw_cmd)
            || rule_cmd.eq_ignore_ascii_case(base)
            || rule_cmd.eq_ignore_ascii_case(base_no_ext)
        {
            return Some(ResumeSuggestion {
                command: base_no_ext.to_string(),
                suggested_command: rule_resume.to_string(),
                kind: ResumeKind::Relaunch,
            });
        }
    }

    if base_lower == "claude" {
        let has_resume_flag = has_any_flag(argv, &["--continue", "-c", "--resume", "-r"]);
        let suggested = if has_resume_flag {
            preserved
        } else if argv.len() > 1 {
            format!("{preserved} --continue")
        } else {
            "claude --continue".to_string()
        };
        return Some(ResumeSuggestion {
            command: "claude".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "agy" {
        let has_resume_flag = has_any_flag(
            argv,
            &[
                "--continue",
                "-c",
                "--resume",
                "--conversation",
                "-r",
                "--chat",
            ],
        );
        let suggested = if has_resume_flag {
            preserved
        } else if argv.len() > 1 {
            format!("{preserved} --continue")
        } else {
            "agy --continue".to_string()
        };
        return Some(ResumeSuggestion {
            command: "agy".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "codex" {
        let has_other_subcmd = argv.get(1).is_some_and(|arg| !arg.starts_with('-'));
        let suggested = if has_other_subcmd {
            preserved
        } else if argv.len() > 1 {
            format!("{preserved} resume --last")
        } else {
            "codex resume --last".to_string()
        };
        return Some(ResumeSuggestion {
            command: "codex".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "gemini" {
        let suggested = if argv.len() > 1 {
            format!("{preserved} --resume")
        } else {
            "gemini --resume".to_string()
        };
        return Some(ResumeSuggestion {
            command: "gemini".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "opencode" {
        let has_resume_flag = has_any_flag(argv, &["--continue", "-c", "--session", "-s"]);
        let suggested = if has_resume_flag {
            preserved
        } else if argv.len() > 1 {
            format!("{preserved} --continue")
        } else {
            "opencode --continue".to_string()
        };
        return Some(ResumeSuggestion {
            command: "opencode".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "aider" {
        let has_resume_flag = has_any_flag(argv, &["--restore-chat-history"]);
        let suggested = if has_resume_flag {
            preserved
        } else if argv.len() > 1 {
            format!("{preserved} --restore-chat-history")
        } else {
            "aider --restore-chat-history".to_string()
        };
        return Some(ResumeSuggestion {
            command: "aider".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "goose" {
        let has_resume = has_subcommand(argv, "session") || has_any_flag(argv, &["--resume", "-r"]);
        let suggested = if has_resume {
            preserved
        } else {
            "goose session --resume".to_string()
        };
        return Some(ResumeSuggestion {
            command: "goose".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "kiro-cli" {
        let suggested = if has_subcommand(argv, "chat") {
            format!("{preserved} --resume")
        } else if argv.len() > 1 {
            format!("{preserved} chat --resume")
        } else {
            "kiro-cli chat --resume".to_string()
        };
        return Some(ResumeSuggestion {
            command: "kiro-cli".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "screen" {
        let suggested = build_screen_resume_command(argv, shell_syntax).unwrap_or(preserved);
        return Some(ResumeSuggestion {
            command: "screen".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    if base_lower == "tmux" {
        let suggested = build_tmux_resume_command(argv, shell_syntax).unwrap_or(preserved);
        return Some(ResumeSuggestion {
            command: "tmux".to_string(),
            suggested_command: suggested,
            kind: ResumeKind::Relaunch,
        });
    }

    Some(ResumeSuggestion {
        command: base_no_ext.to_string(),
        suggested_command: preserved,
        kind,
    })
}

fn build_screen_resume_command(argv: &[String], shell_syntax: ShellSyntax) -> Option<String> {
    if argv.len() <= 1 {
        return Some("screen -d -R".to_string());
    }

    // Respect explicit attach/query/control invocations as-is.
    let has_attach_or_control = argv.iter().skip(1).any(|arg| {
        matches!(
            arg.as_str(),
            "-r" | "-R" | "-RR" | "-x" | "-d" | "-D" | "-ls" | "-list" | "-wipe" | "-X" | "-Q"
        ) || (arg.starts_with('-')
            && !arg.starts_with("--")
            && arg[1..]
                .chars()
                .any(|c| matches!(c, 'r' | 'R' | 'x' | 'd' | 'D' | 'X' | 'Q')))
    });
    if has_attach_or_control {
        return None;
    }

    // Simple `screen -S <name>` -> clean idiomatic `screen -d -R <name>` (reattaches if detached,
    // or creates `<name>` if not running).
    if argv.len() == 3 && argv[1] == "-S" && !argv[2].starts_with('-') {
        let mut rebuilt = vec![
            argv[0].clone(),
            "-d".to_string(),
            "-R".to_string(),
            argv[2].clone(),
        ];
        // Normalize bare command basename for readability when argv[0] is `/usr/bin/screen`.
        if command_basename(&rebuilt[0]).eq_ignore_ascii_case("screen") {
            rebuilt[0] = "screen".to_string();
        }
        return format_argv_for_shell(&rebuilt, shell_syntax);
    }

    // `screen -S <name> <extra...>` or other creation flags -> insert `-d -R` after `screen`
    // so GNU screen reattaches to the existing named session or creates it with the original args.
    let mut rebuilt = Vec::with_capacity(argv.len() + 2);
    rebuilt.push(
        if command_basename(&argv[0]).eq_ignore_ascii_case("screen") {
            "screen".to_string()
        } else {
            argv[0].clone()
        },
    );
    rebuilt.push("-d".to_string());
    rebuilt.push("-R".to_string());
    rebuilt.extend(argv.iter().skip(1).cloned());
    format_argv_for_shell(&rebuilt, shell_syntax)
}

fn build_tmux_resume_command(argv: &[String], shell_syntax: ShellSyntax) -> Option<String> {
    if argv.len() <= 1 {
        return Some("tmux new-session -A".to_string());
    }

    // Locate `new` or `new-session` subcommand (skipping any global tmux flags like `-L sock`).
    let mut subcmd_idx = None;
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if matches!(arg, "-f" | "-L" | "-S" | "-T" | "-c") {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        if matches!(arg, "new" | "new-session") {
            subcmd_idx = Some(i);
        }
        break;
    }

    let idx = subcmd_idx?;
    let sub_args = &argv[idx + 1..];
    let already_has_attach_flag =
        sub_args
            .iter()
            .take_while(|arg| arg.as_str() != "--")
            .any(|arg| {
                arg == "-A"
                    || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('A'))
            });
    if already_has_attach_flag {
        return None;
    }

    let mut rebuilt = Vec::with_capacity(argv.len() + 1);
    for (pos, arg) in argv.iter().enumerate() {
        if pos == 0 && command_basename(arg).eq_ignore_ascii_case("tmux") {
            rebuilt.push("tmux".to_string());
        } else {
            rebuilt.push(arg.clone());
        }
        if pos == idx {
            rebuilt.push("-A".to_string());
        }
    }
    format_argv_for_shell(&rebuilt, shell_syntax)
}

fn has_subcommand(argv: &[String], subcommand: &str) -> bool {
    argv.iter()
        .skip(1)
        .any(|arg| arg.eq_ignore_ascii_case(subcommand))
}

fn has_any_flag(argv: &[String], flags: &[&str]) -> bool {
    argv.iter().skip(1).any(|arg| {
        flags.iter().any(|flag| {
            arg == flag
                || arg
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('='))
        })
    })
}

fn is_safe_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn is_uuid_like(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn file_uri_to_path(uri: &str) -> Option<String> {
    if !uri
        .as_bytes()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"file://"))
    {
        return None;
    }
    let after = &uri[7..];
    let raw = if after.len() >= 3
        && after.as_bytes()[0] == b'/'
        && after.as_bytes()[1].is_ascii_alphabetic()
        && after.as_bytes()[2] == b':'
    {
        &after[1..]
    } else if after.starts_with('/') {
        after
    } else {
        let idx = after.find('/')?;
        &after[idx..]
    };
    Some(percent_decode_uri(raw))
}

fn percent_decode_uri(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn normalize_compare_path(p: &str) -> String {
    let trimmed = p.trim();
    if trimmed == "/" {
        return "/".to_string();
    }
    trimmed.trim_end_matches(['/', '\\']).to_string()
}

fn command_basename(raw: &str) -> &str {
    raw.rsplit(['/', '\\']).next().unwrap_or(raw)
}

fn strip_exe_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        &name[..bytes.len() - 4]
    } else {
        name
    }
}

fn contains_control_char(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn is_safe_unquoted_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '_' | '.' | '/' | ':' | '@' | '%' | '+' | '=' | ',' | '-')
}

fn is_safe_powershell_unquoted_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':' | '=' | '-')
}

fn is_safe_cmd_unquoted_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '\\' | ':' | '=' | '-')
}

fn format_argv_for_shell(argv: &[String], shell_syntax: ShellSyntax) -> Option<String> {
    if argv.is_empty() || argv.iter().any(|arg| contains_control_char(arg)) {
        return None;
    }
    let quoted: Vec<String> = argv
        .iter()
        .map(|arg| quote_arg_for_shell(arg, shell_syntax))
        .collect();
    let joined = quoted.join(" ");
    // In PowerShell, a statement beginning with a quoted string is parsed in expression mode
    // instead of command mode; prefix with `& ` whenever the executable itself is quoted.
    if shell_syntax == ShellSyntax::PowerShell && quoted[0].starts_with('\'') {
        Some(format!("& {joined}"))
    } else {
        Some(joined)
    }
}

fn quote_arg_for_shell(arg: &str, shell_syntax: ShellSyntax) -> String {
    match shell_syntax {
        ShellSyntax::Posix => {
            if !arg.is_empty() && arg.chars().all(is_safe_unquoted_char) {
                return arg.to_string();
            }
            let escaped = arg.replace('\'', "'\\''");
            format!("'{escaped}'")
        }
        ShellSyntax::PowerShell => {
            if !arg.is_empty() && arg.chars().all(is_safe_powershell_unquoted_char) {
                return arg.to_string();
            }
            // PowerShell single-quoted strings are fully literal; embedded `'` escapes as `''`.
            let escaped = arg.replace('\'', "''");
            format!("'{escaped}'")
        }
        ShellSyntax::Cmd => {
            if !arg.is_empty() && arg.chars().all(is_safe_cmd_unquoted_char) {
                return arg.to_string();
            }
            let escaped = arg.replace('"', "\\\"");
            format!("\"{escaped}\"")
        }
    }
}

/// Extract the foreground command name and `argv` from a recorded shell command line such as
/// `cd /path && agy --resume <id>` or `OUTREACH_AUTOSTART=1 python3 -u script.py`.
///
/// Splits on unquoted command separators (`&&`, `||`, `;`), inspects the final command segment,
/// strips leading `KEY=VAL` env assignments and `env`/`exec`/`command` wrappers, and ignores
/// trivial shell builtins (`cd`, `export`, `set`, `exit`, `clear`, etc.).
pub fn extract_fg_cmd_argv_from_shell_line(cmd_text: &str) -> Option<(String, Vec<String>)> {
    let trimmed = cmd_text.trim();
    if trimmed.is_empty() || contains_control_char(trimmed) {
        return None;
    }

    let segment = last_shell_command_segment(trimmed)?;
    let tokens = split_shell_words(segment);
    if tokens.is_empty() {
        return None;
    }

    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        if is_env_assignment(tok) {
            idx += 1;
            continue;
        }
        if matches!(tok, "exec" | "command" | "builtin" | "nohup" | "&") {
            idx += 1;
            continue;
        }
        if tok == "env" {
            idx += 1;
            while idx < tokens.len() {
                let arg = tokens[idx].as_str();
                if arg == "--" {
                    idx += 1;
                    break;
                }
                if arg == "-u" || arg == "-C" {
                    idx = (idx + 2).min(tokens.len());
                    continue;
                }
                if arg.starts_with('-') || is_env_assignment(arg) {
                    idx += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        break;
    }

    if idx >= tokens.len() {
        return None;
    }

    let argv = tokens[idx..].to_vec();
    let base = strip_exe_suffix(command_basename(&argv[0])).to_ascii_lowercase();
    if base.is_empty() || is_trivial_shell_builtin(&base) {
        return None;
    }

    Some((base, argv))
}

fn last_shell_command_segment(input: &str) -> Option<&str> {
    let bytes = input.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut seg_start = 0usize;
    let mut last_non_empty: Option<&str> = None;

    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            let sep_len = if b == b';' {
                1
            } else if (b == b'&' && bytes.get(i + 1) == Some(&b'&'))
                || (b == b'|' && bytes.get(i + 1) == Some(&b'|'))
            {
                2
            } else {
                0
            };
            if sep_len > 0 {
                let seg = input[seg_start..i].trim();
                if !seg.is_empty() {
                    last_non_empty = Some(seg);
                }
                i += sep_len;
                seg_start = i;
                continue;
            }
        }
        i += 1;
    }

    let tail = input[seg_start..].trim();
    if !tail.is_empty() {
        last_non_empty = Some(tail);
    }
    last_non_empty
}

fn split_shell_words(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in segment.chars() {
        if escaped {
            current.push(ch);
            has_token = true;
            escaped = false;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            has_token = true;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            has_token = true;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            has_token = true;
            continue;
        }
        if !in_single && !in_double && ch.is_whitespace() {
            if has_token {
                out.push(std::mem::take(&mut current));
                has_token = false;
            }
            continue;
        }
        current.push(ch);
        has_token = true;
    }

    if has_token {
        out.push(current);
    }
    out
}

fn is_env_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_trivial_shell_builtin(cmd: &str) -> bool {
    matches!(
        cmd,
        "cd" | "export"
            | "set"
            | "unset"
            | "alias"
            | "unalias"
            | "source"
            | "."
            | "exit"
            | "logout"
            | "clear"
            | "cls"
            | "history"
            | "pwd"
            | "echo"
            | "printf"
            | "true"
            | "false"
            | "return"
            | "bg"
            | "fg"
            | "jobs"
            | "wait"
            | "kill"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_fg_cmd_handles_compound_and_ai_cli_lines() {
        assert_eq!(
            extract_fg_cmd_argv_from_shell_line(
                "cd /home/kali/Documents/MyProjects/PHPVulSoltest && agy --resume d76a95a6-16c6-4ea8-84b0-8ccdea997386"
            ),
            Some((
                "agy".to_string(),
                vec![
                    "agy".to_string(),
                    "--resume".to_string(),
                    "d76a95a6-16c6-4ea8-84b0-8ccdea997386".to_string(),
                ],
            ))
        );

        assert_eq!(
            extract_fg_cmd_argv_from_shell_line(
                "agy --conversation=36b51f6d-27fb-45c4-9cf4-dd9b43f8af74"
            ),
            Some((
                "agy".to_string(),
                vec![
                    "agy".to_string(),
                    "--conversation=36b51f6d-27fb-45c4-9cf4-dd9b43f8af74".to_string(),
                ],
            ))
        );

        assert_eq!(
            extract_fg_cmd_argv_from_shell_line("agy"),
            Some(("agy".to_string(), vec!["agy".to_string()]))
        );

        assert_eq!(
            extract_fg_cmd_argv_from_shell_line(
                "OUTREACH_AUTOSTART=1 python3 -u \"/tmp/my script.py\""
            ),
            Some((
                "python3".to_string(),
                vec![
                    "python3".to_string(),
                    "-u".to_string(),
                    "/tmp/my script.py".to_string(),
                ],
            ))
        );

        assert_eq!(extract_fg_cmd_argv_from_shell_line("cd /tmp"), None);
        assert_eq!(extract_fg_cmd_argv_from_shell_line("export FOO=1"), None);
    }

    #[test]
    fn screen_and_tmux_suggest_idempotent_reattach_commands() {
        let s_named = suggest_resume(
            "screen",
            &["screen".into(), "-S".into(), "myjob".into()],
            true,
            &[],
        )
        .expect("screen named");
        assert_eq!(s_named.kind, ResumeKind::Relaunch);
        assert_eq!(s_named.suggested_command, "screen -d -R myjob");

        let s_extra = suggest_resume(
            "/usr/bin/screen",
            &[
                "/usr/bin/screen".into(),
                "-S".into(),
                "myjob".into(),
                "htop".into(),
            ],
            false,
            &[],
        )
        .expect("screen extra");
        assert_eq!(s_extra.suggested_command, "screen -d -R -S myjob htop");

        let s_bare = suggest_resume("screen", &["screen".into()], false, &[]).expect("screen bare");
        assert_eq!(s_bare.suggested_command, "screen -d -R");

        let s_already = suggest_resume(
            "screen",
            &["screen".into(), "-x".into(), "shared".into()],
            false,
            &[],
        )
        .expect("screen already attach");
        assert_eq!(s_already.suggested_command, "screen -x shared");

        let t_new = suggest_resume(
            "tmux",
            &["tmux".into(), "new".into(), "-s".into(), "backend".into()],
            true,
            &[],
        )
        .expect("tmux new");
        assert_eq!(t_new.kind, ResumeKind::Relaunch);
        assert_eq!(t_new.suggested_command, "tmux new -A -s backend");

        let t_new_session = suggest_resume(
            "/usr/bin/tmux",
            &[
                "/usr/bin/tmux".into(),
                "new-session".into(),
                "-s".into(),
                "api".into(),
                "-c".into(),
                "/srv/app".into(),
            ],
            true,
            &[],
        )
        .expect("tmux new-session");
        assert_eq!(
            t_new_session.suggested_command,
            "tmux new-session -A -s api -c /srv/app"
        );

        let t_already_a = suggest_resume(
            "tmux",
            &[
                "tmux".into(),
                "new-session".into(),
                "-As".into(),
                "api".into(),
            ],
            false,
            &[],
        )
        .expect("tmux already -As");
        assert_eq!(t_already_a.suggested_command, "tmux new-session -As api");

        let t_bare = suggest_resume("tmux", &["tmux".into()], false, &[]).expect("tmux bare");
        assert_eq!(t_bare.suggested_command, "tmux new-session -A");

        let t_attach = suggest_resume(
            "tmux",
            &["tmux".into(), "attach".into(), "-t".into(), "api".into()],
            false,
            &[],
        )
        .expect("tmux attach");
        assert_eq!(t_attach.suggested_command, "tmux attach -t api");
    }

    #[test]
    fn kiro_cli_supports_multi_instance_chat_resume_and_preserves_explicit_flags() {
        let default_rules = crate::config::Config::default().smart_resume_rules;

        let bare = suggest_resume("kiro-cli", &["kiro-cli".into()], true, &default_rules)
            .expect("kiro-cli bare");
        assert_eq!(bare.kind, ResumeKind::Relaunch);
        assert_eq!(bare.command, "kiro-cli");
        assert_eq!(bare.suggested_command, "kiro-cli chat --resume");

        let chat_bare = suggest_resume(
            "/home/kali/.local/bin/kiro-cli",
            &["/home/kali/.local/bin/kiro-cli".into(), "chat".into()],
            true,
            &[],
        )
        .expect("kiro-cli chat");
        assert_eq!(chat_bare.kind, ResumeKind::Relaunch);
        assert_eq!(
            chat_bare.suggested_command,
            "/home/kali/.local/bin/kiro-cli chat --resume"
        );

        let chat_agent = suggest_resume(
            "kiro-cli",
            &[
                "kiro-cli".into(),
                "chat".into(),
                "--agent".into(),
                "backend".into(),
            ],
            false,
            &[],
        )
        .expect("kiro-cli chat --agent");
        assert_eq!(
            chat_agent.suggested_command,
            "kiro-cli chat --agent backend --resume"
        );

        let resume_id = suggest_resume(
            "kiro-cli",
            &[
                "kiro-cli".into(),
                "chat".into(),
                "--resume-id".into(),
                "sess-9f2a8c".into(),
            ],
            true,
            &default_rules,
        )
        .expect("kiro-cli --resume-id");
        assert_eq!(
            resume_id.suggested_command,
            "kiro-cli chat --resume-id sess-9f2a8c"
        );

        let picker = suggest_resume(
            "kiro-cli",
            &["kiro-cli".into(), "chat".into(), "--resume-picker".into()],
            false,
            &default_rules,
        )
        .expect("kiro-cli --resume-picker");
        assert_eq!(picker.suggested_command, "kiro-cli chat --resume-picker");

        let doctor = suggest_resume(
            "kiro-cli",
            &["kiro-cli".into(), "doctor".into()],
            false,
            &default_rules,
        )
        .expect("kiro-cli doctor");
        assert_eq!(doctor.suggested_command, "kiro-cli doctor");
    }
}
