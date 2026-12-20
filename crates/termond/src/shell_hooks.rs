use std::path::{Path, PathBuf};
use thiserror::Error;

const BASH_INIT_SCRIPT: &str = r#"# Termon non-invasive bash integration (read-only shim; never modifies ~/.bashrc)
if [ -r /etc/profile ] && shopt -q login_shell 2>/dev/null; then
    . /etc/profile
fi
if [ -r /etc/bash.bashrc ]; then
    . /etc/bash.bashrc
fi
if [ -n "${HOME:-}" ] && [ -r "${HOME}/.bashrc" ]; then
    . "${HOME}/.bashrc"
fi

if [ "${TERMON_INCOGNITO:-0}" = "1" ]; then
    export HISTFILE=/dev/null
    export HISTFILESIZE=0
fi

__termon_url_encode_path() {
    local raw="$1"
    local out=""
    local i char hex
    local LC_ALL=C
    for (( i=0; i<${#raw}; i++ )); do
        char="${raw:i:1}"
        case "$char" in
            [a-zA-Z0-9._~/-]) out+="$char" ;;
            *) printf -v hex '%%%02X' "'$char"; out+="$hex" ;;
        esac
    done
    printf '%s' "$out"
}

__termon_orig_prompt_is_array=0
__termon_orig_prompt_command=""
__termon_orig_prompt_arr=()
if declare -p PROMPT_COMMAND 2>/dev/null | grep -q 'declare -a'; then
    __termon_orig_prompt_is_array=1
    __termon_orig_prompt_arr=("${PROMPT_COMMAND[@]}")
else
    __termon_orig_prompt_command="${PROMPT_COMMAND:-}"
fi

__termon_in_prompt=0
__termon_cmd_active=0

__termon_preexec() {
    if [ "$__termon_in_prompt" = "1" ] || [ -n "${COMP_LINE:-}" ]; then
        return
    fi
    case "${BASH_COMMAND:-}" in
        __termon_prompt_command|__termon_prompt_command\ *) return ;;
    esac
    if [ "$__termon_cmd_active" = "0" ]; then
        __termon_cmd_active=1
        printf '\033]133;C\007'
    fi
}

__termon_prompt_command() {
    local ec=$?
    __termon_in_prompt=1
    if [ "$__termon_cmd_active" = "1" ]; then
        printf '\033]133;D;%s\007' "$ec"
        __termon_cmd_active=0
    fi
    if [ "$__termon_orig_prompt_is_array" = "1" ]; then
        local __cmd
        for __cmd in "${__termon_orig_prompt_arr[@]}"; do
            if [ -n "$__cmd" ]; then
                (exit "$ec")
                eval "$__cmd"
            fi
        done
    elif [ -n "$__termon_orig_prompt_command" ]; then
        (exit "$ec")
        eval "$__termon_orig_prompt_command"
    fi
    local host="${HOSTNAME:-localhost}"
    local encoded_pwd
    encoded_pwd="$(__termon_url_encode_path "$PWD")"
    printf '\033]7;file://%s%s\007' "$host" "$encoded_pwd"
    case "${PS1:-}" in
        *$'\033]133;A\007'*) ;;
        *) PS1=$'\[\033]133;A\007\]'"${PS1:-}"$'\[\033]133;B\007\]' ;;
    esac
    __termon_in_prompt=0
}

PROMPT_COMMAND="__termon_prompt_command"
trap '__termon_preexec' DEBUG
"#;

const ZSH_ENV_SCRIPT: &str = r#"# Termon non-invasive zsh env shim (preserves user .zshenv without modifying $HOME)
__termon_shim_zdotdir="${ZDOTDIR:-}"
if [ -r "${TERMON_ORIG_ZDOTDIR:-$HOME}/.zshenv" ]; then
    source "${TERMON_ORIG_ZDOTDIR:-$HOME}/.zshenv"
fi
if [ "${ZDOTDIR:-}" != "$__termon_shim_zdotdir" ] && [ -n "${ZDOTDIR:-}" ]; then
    export TERMON_ORIG_ZDOTDIR="$ZDOTDIR"
fi
export ZDOTDIR="$__termon_shim_zdotdir"
unset __termon_shim_zdotdir
"#;

const ZSH_RC_SCRIPT: &str = r#"# Termon non-invasive zsh integration (read-only shim; never modifies ~/.zshrc)
if [ -n "${TERMON_ORIG_ZDOTDIR:-}" ]; then
    export ZDOTDIR="$TERMON_ORIG_ZDOTDIR"
    unset TERMON_ORIG_ZDOTDIR
else
    unset ZDOTDIR
fi

if [ -r "${ZDOTDIR:-$HOME}/.zshrc" ]; then
    source "${ZDOTDIR:-$HOME}/.zshrc"
fi

if [ "${TERMON_INCOGNITO:-0}" = "1" ]; then
    export HISTFILE=/dev/null
    SAVEHIST=0
fi

autoload -Uz add-zsh-hook 2>/dev/null || true

__termon_url_encode_path() {
    local raw="$1"
    local out=""
    local i char hex
    local LC_ALL=C
    for (( i=1; i<=${#raw}; i++ )); do
        char="${raw[i]}"
        case "$char" in
            [a-zA-Z0-9._~/-]) out+="$char" ;;
            *) printf -v hex '%%%02X' "'$char"; out+="$hex" ;;
        esac
    done
    printf '%s' "$out"
}

typeset -g __termon_cmd_active=0

__termon_wrap_ps1() {
    case "${PS1:-}" in
        *$'\033]133;A\007'*) ;;
        *) PS1=$'%{\033]133;A\007%}'"${PS1:-}"$'%{\033]133;B\007%}' ;;
    esac
}

__termon_precmd() {
    local ec=$?
    if [ "$__termon_cmd_active" = "1" ]; then
        printf '\033]133;D;%s\007' "$ec"
        __termon_cmd_active=0
    fi
    local host="${HOST:-localhost}"
    local encoded_pwd
    encoded_pwd="$(__termon_url_encode_path "$PWD")"
    printf '\033]7;file://%s%s\007' "$host" "$encoded_pwd"
    __termon_wrap_ps1
}

__termon_preexec() {
    __termon_cmd_active=1
    local encoded_cmd
    encoded_cmd="$(__termon_url_encode_path "$1")"
    printf '\033]633;E;%s;%s\007\033]133;C\007' "$encoded_cmd" "${TERMON_NONCE:-}"
}

if typeset -f add-zsh-hook >/dev/null 2>&1; then
    add-zsh-hook precmd __termon_precmd
    add-zsh-hook preexec __termon_preexec
fi

__termon_wrap_ps1
"#;

const FISH_HOOK_SCRIPT: &str = r#"# Termon non-invasive fish integration (read-only shim; never modifies ~/.config/fish/config.fish)
if test "$TERMON_INCOGNITO" = "1"
    set -gx fish_private_mode 1
end
if test "$TERMON_RESTORED" = "1"
    set -g fish_greeting ""
end

if status is-interactive
    function __termon_osc7 --on-variable PWD
        set -l encoded (string escape --style=url -- "$PWD" | string replace -a '%2F' '/'; or true)
        set -l host (hostname 2>/dev/null; or echo localhost)
        printf '\033]7;file://%s%s\007' "$host" "$encoded"
    end

    function __termon_preexec --on-event fish_preexec
        set -l encoded_cmd (string escape --style=url -- "$argv[1]"; or true)
        printf '\033]633;E;%s;%s\007\033]133;C\007' "$encoded_cmd" "$TERMON_NONCE"
    end

    function __termon_postexec --on-event fish_postexec
        set -l ec $status
        printf '\033]133;D;%s\007' "$ec"
    end

    function __termon_on_prompt --on-event fish_prompt
        __termon_osc7
    end

    if functions -q fish_prompt; and not functions -q __termon_orig_fish_prompt
        functions -c fish_prompt __termon_orig_fish_prompt
        function fish_prompt
            printf '\033]133;A\007'
            __termon_orig_fish_prompt
            printf '\033]133;B\007'
        end
    end
end
"#;

const PWSH_INIT_SCRIPT: &str = r#"# Termon non-invasive PowerShell integration (read-only shim; never modifies $PROFILE)
if ($env:TERMON_INCOGNITO -eq '1') {
    if (Get-Command Set-PSReadLineOption -ErrorAction SilentlyContinue) {
        Set-PSReadLineOption -HistorySaveStyle SaveNothing
    }
}

if (-not (Get-Variable -Name __TermonHooked -Scope Global -ErrorAction SilentlyContinue)) {
    $global:__TermonHooked = $true
    $global:__TermonOrigPrompt = $function:prompt
    $global:__TermonHasRanCommand = $false
    $global:__TermonLastErrorCount = $global:Error.Count
    $global:__TermonLastErrorHead = if ($global:Error.Count -gt 0) { $global:Error[0] } else { $null }

    if (Get-Command PSConsoleHostReadLine -ErrorAction SilentlyContinue) {
        $global:__TermonOrigReadLine = $function:PSConsoleHostReadLine
        function global:PSConsoleHostReadLine {
            $line = & $global:__TermonOrigReadLine
            if (-not [string]::IsNullOrWhiteSpace($line)) {
                $e = [char]27
                $a = [char]7
                $encodedCmd = [Uri]::EscapeDataString($line)
                $nonce = if ($env:TERMON_NONCE) { $env:TERMON_NONCE } else { "" }
                $global:__TermonLastErrorCount = $global:Error.Count
                $global:__TermonLastErrorHead = if ($global:Error.Count -gt 0) { $global:Error[0] } else { $null }
                [Console]::Write("${e}]633;E;${encodedCmd};${nonce}${a}${e}]133;C${a}")
                $global:__TermonHasRanCommand = $true
            }
            return $line
        }
    }

    function global:prompt {
        $origSuccess = $?
        $hadNewError = ($global:Error.Count -gt 0) -and (
            ($global:Error.Count -ne $global:__TermonLastErrorCount) -or
            (-not [object]::ReferenceEquals($global:Error[0], $global:__TermonLastErrorHead))
        )
        $ec = if ($origSuccess -and -not $hadNewError) {
            0
        } elseif (-not $hadNewError -and $null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {
            $LASTEXITCODE
        } else {
            1
        }
        $e = [char]27
        $a = [char]7
        $out = ""
        if ($global:__TermonHasRanCommand) {
            $out += "${e}]133;D;${ec}${a}"
            $global:__TermonHasRanCommand = $false
        }
        $global:__TermonLastErrorCount = $global:Error.Count
        $global:__TermonLastErrorHead = if ($global:Error.Count -gt 0) { $global:Error[0] } else { $null }
        $providerPath = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
        if ($providerPath) {
            $uriPath = $providerPath.Replace('\', '/')
            $encoded = [Uri]::EscapeDataString($uriPath).Replace('%2F', '/').Replace('%3A', ':')
            $out += "${e}]7;file:///${encoded}${a}"
        }
        $out += "${e}]133;A${a}"
        if ($global:__TermonOrigPrompt) {
            $out += & $global:__TermonOrigPrompt
        } else {
            $out += "PS $($ExecutionContext.SessionState.Path.CurrentLocation)> "
        }
        $out += "${e}]133;B${a}"
        return $out
    }
}
"#;

/// Errors returned while preparing non-invasive shell hook scripts.
#[derive(Debug, Error)]
pub enum ShellHookError {
    #[error("failed to create or update shell hook files: {0}")]
    Io(#[from] std::io::Error),
}

/// Supported shell families for hook injection and incognito isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
    Pwsh,
    Powershell,
    Cmd,
    Other,
}

impl ShellKind {
    /// Identify the shell family from an executable path or command name.
    pub fn from_shell_path(shell: &str) -> Self {
        let trimmed = shell.trim();
        let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
        let base_no_exe = strip_exe_suffix(base);
        match base_no_exe.to_ascii_lowercase().as_str() {
            "zsh" => Self::Zsh,
            "bash" => Self::Bash,
            "fish" => Self::Fish,
            "pwsh" => Self::Pwsh,
            "powershell" => Self::Powershell,
            "cmd" => Self::Cmd,
            _ => Self::Other,
        }
    }
}

/// Prepared shell command line and environment variables for spawning a PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellLaunchSpec {
    pub shell_kind: ShellKind,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env_set: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    /// Per-pane random nonce injected as `TERMON_NONCE` when shell integration hooks are enabled.
    pub osc_nonce: Option<String>,
}

impl ShellLaunchSpec {
    /// Convert this launch specification into a [`portable_pty::CommandBuilder`].
    pub fn to_command_builder(&self) -> portable_pty::CommandBuilder {
        let mut cmd = portable_pty::CommandBuilder::new(&self.program);
        for arg in &self.args {
            cmd.arg(arg);
        }
        cmd.cwd(&self.cwd);
        for key in &self.env_remove {
            cmd.env_remove(key);
        }
        for (key, val) in &self.env_set {
            cmd.env(key, val);
        }
        cmd
    }
}

/// Return the platform default shell binary path or command.
///
/// Picks `$SHELL` on Unix (falling back to `/bin/zsh` on macOS and `/bin/bash` on Linux/other Unix)
/// and prefers `pwsh.exe` over `powershell.exe` on Windows.
pub fn default_shell() -> String {
    #[cfg(unix)]
    {
        if let Ok(shell) = std::env::var("SHELL") {
            let trimmed = shell.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        #[cfg(target_os = "macos")]
        {
            "/bin/zsh".to_string()
        }
        #[cfg(not(target_os = "macos"))]
        {
            "/bin/bash".to_string()
        }
    }

    #[cfg(windows)]
    {
        if let Ok(shell) = std::env::var("SHELL") {
            let trimmed = shell.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if binary_exists_in_path("pwsh.exe") {
            "pwsh.exe".to_string()
        } else {
            "powershell.exe".to_string()
        }
    }
}

/// Write non-invasive read-only shell hooks into `runtime_dir/hooks` (if enabled) and build a
/// [`ShellLaunchSpec`] with optional incognito history isolation.
pub fn prepare_shell_launch(
    shell: &str,
    cwd: &Path,
    enable_hooks: bool,
    incognito: bool,
    runtime_dir: &Path,
) -> Result<ShellLaunchSpec, ShellHookError> {
    let shell_kind = ShellKind::from_shell_path(shell);
    let mut args = Vec::new();
    let mut env_set = Vec::new();
    let mut env_remove = Vec::new();

    if incognito {
        env_set.push(("TERMON_INCOGNITO".to_string(), "1".to_string()));
    } else {
        env_remove.push("TERMON_INCOGNITO".to_string());
    }

    let hooks_dir = runtime_dir.join("hooks");
    let osc_nonce = if enable_hooks
        && matches!(
            shell_kind,
            ShellKind::Zsh
                | ShellKind::Bash
                | ShellKind::Fish
                | ShellKind::Pwsh
                | ShellKind::Powershell
        ) {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        env_set.push(("TERMON_NONCE".to_string(), nonce.clone()));
        Some(nonce)
    } else {
        env_remove.push("TERMON_NONCE".to_string());
        None
    };

    match shell_kind {
        ShellKind::Zsh => {
            if incognito {
                env_set.push(("HISTFILE".to_string(), "/dev/null".to_string()));
            }
            if enable_hooks {
                let zsh_dir = hooks_dir.join("zsh");
                let zshenv_path = zsh_dir.join(".zshenv");
                let zshrc_path = zsh_dir.join(".zshrc");
                write_readonly_if_changed(&zshenv_path, ZSH_ENV_SCRIPT)?;
                write_readonly_if_changed(&zshrc_path, ZSH_RC_SCRIPT)?;

                if let Ok(orig_zdotdir) = std::env::var("ZDOTDIR") {
                    let trimmed = orig_zdotdir.trim();
                    if !trimmed.is_empty() && Path::new(trimmed) != zsh_dir {
                        env_set.push(("TERMON_ORIG_ZDOTDIR".to_string(), trimmed.to_string()));
                    }
                }
                env_set.push((
                    "ZDOTDIR".to_string(),
                    zsh_dir.to_string_lossy().into_owned(),
                ));
            }
        }
        ShellKind::Bash => {
            if incognito {
                env_set.push(("HISTFILE".to_string(), "/dev/null".to_string()));
            }
            if enable_hooks {
                let bash_init = hooks_dir.join("bash-init.sh");
                write_readonly_if_changed(&bash_init, BASH_INIT_SCRIPT)?;
                args.push("--rcfile".to_string());
                args.push(bash_init.to_string_lossy().into_owned());
            }
        }
        ShellKind::Fish => {
            if incognito {
                env_set.push(("fish_private_mode".to_string(), "1".to_string()));
            }
            if enable_hooks {
                let fish_hook = hooks_dir
                    .join("fish")
                    .join("vendor_conf.d")
                    .join("termon.fish");
                write_readonly_if_changed(&fish_hook, FISH_HOOK_SCRIPT)?;

                let hooks_root = hooks_dir.to_string_lossy();
                let existing = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
                let xdg_data_dirs = if existing.trim().is_empty() {
                    format!("{hooks_root}:/usr/local/share:/usr/share")
                } else {
                    format!("{hooks_root}:{existing}")
                };
                env_set.push(("XDG_DATA_DIRS".to_string(), xdg_data_dirs));
            }
        }
        ShellKind::Pwsh | ShellKind::Powershell => {
            if enable_hooks {
                let pwsh_init = hooks_dir.join("pwsh-init.ps1");
                write_readonly_if_changed(&pwsh_init, PWSH_INIT_SCRIPT)?;
                let escaped_path = ps_single_quote(&pwsh_init.to_string_lossy());
                let mut command = format!(". '{escaped_path}'");
                if incognito {
                    command.push_str(
                        "; if (Get-Command Set-PSReadLineOption -ErrorAction SilentlyContinue) { Set-PSReadLineOption -HistorySaveStyle SaveNothing }",
                    );
                }
                args.push("-NoLogo".to_string());
                args.push("-ExecutionPolicy".to_string());
                args.push("Bypass".to_string());
                args.push("-NoExit".to_string());
                args.push("-Command".to_string());
                args.push(command);
            } else if incognito {
                args.push("-NoLogo".to_string());
                args.push("-ExecutionPolicy".to_string());
                args.push("Bypass".to_string());
                args.push("-NoExit".to_string());
                args.push("-Command".to_string());
                args.push(
                    "if (Get-Command Set-PSReadLineOption -ErrorAction SilentlyContinue) { Set-PSReadLineOption -HistorySaveStyle SaveNothing }".to_string(),
                );
            }
        }
        ShellKind::Cmd => {}
        ShellKind::Other => {
            if incognito {
                env_set.push(("HISTFILE".to_string(), "/dev/null".to_string()));
            }
        }
    }

    Ok(ShellLaunchSpec {
        shell_kind,
        program: shell.to_string(),
        args,
        cwd: cwd.to_path_buf(),
        env_set,
        env_remove,
        osc_nonce,
    })
}

fn write_readonly_if_changed(path: &Path, content: &str) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == content {
            enforce_readonly(path)?;
            return Ok(());
        }
    }

    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("hook");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_path, content)?;
    enforce_readonly(&tmp_path)?;

    if path.exists() {
        make_writable_best_effort(path);
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

fn enforce_readonly(path: &Path) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444))?;
    }
    #[cfg(not(unix))]
    {
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(path, perms)?;
    }
    Ok(())
}

fn make_writable_best_effort(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

fn strip_exe_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        &name[..bytes.len() - 4]
    } else {
        name
    }
}

fn ps_single_quote(raw: &str) -> String {
    raw.replace('\'', "''")
}

#[cfg(windows)]
fn binary_exists_in_path(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(binary).is_file())
}

#[cfg(test)]
mod tests {
    use super::{BASH_INIT_SCRIPT, ZSH_RC_SCRIPT};

    #[test]
    fn zsh_and_bash_hooks_use_ansi_c_quoting_for_osc133_ps1_escapes() {
        // Issue #7: zsh does not interpret \033/\007 inside plain double quotes.
        assert!(
            ZSH_RC_SCRIPT.contains(r#"PS1=$'%{\033]133;A\007%}'"${PS1:-}"$'%{\033]133;B\007%}'"#),
            "zsh hook must use ANSI-C quoting ($'...') for OSC 133 PS1 markers"
        );
        assert!(
            !ZSH_RC_SCRIPT.contains(r#"PS1="%{\033]133;A\007%}"#),
            "zsh hook must not emit literal \\033 inside double quotes"
        );
        assert!(
            BASH_INIT_SCRIPT
                .contains(r#"PS1=$'\[\033]133;A\007\]'"${PS1:-}"$'\[\033]133;B\007\]'"#),
            "bash hook must use ANSI-C quoting so the OSC 133 case guard matches on repeat prompts"
        );
    }
}
