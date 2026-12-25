//! OS-appropriate shell command builders, process-group cleanup, and path utilities.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Stdio;

/// Secret credential environment variables stripped from every LLM-spawned child shell
/// so commands executed by the agent cannot passively read host API keys or gateway tokens.
pub const SCRUBBED_SHELL_ENV_VARS: &[&str] = &[
    "MODESTY_GATEWAY_TOKEN",
    "OPENROUTER_API_KEY",
    "NOUS_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "BRAVE_API_KEY",
    "TAVILY_API_KEY",
    "EXA_API_KEY",
    "TELEGRAM_BOT_TOKEN",
    "DISCORD_BOT_TOKEN",
    "TWILIO_AUTH_TOKEN",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
];

/// Build an async OS-appropriate shell command (`sh -c` on Unix, PowerShell on
/// Windows with `CREATE_NO_WINDOW` so background commands do not flash consoles),
/// stripping known secret environment variables before spawn.
pub fn build_shell_command(command: &str) -> tokio::process::Command {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command).process_group(0);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = tokio::process::Command::new("powershell.exe");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            command,
        ])
        .creation_flags(CREATE_NO_WINDOW);
        c
    };
    for var in SCRUBBED_SHELL_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

/// Build a synchronous OS-appropriate shell command (`sh -c` on Unix,
/// PowerShell on Windows with `CREATE_NO_WINDOW`), stripping known secret
/// environment variables before spawn.
pub fn build_sync_shell_command(command: &str) -> std::process::Command {
    #[cfg(unix)]
    let mut cmd = {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("sh");
        c.arg("-c").arg(command).process_group(0);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = std::process::Command::new("powershell.exe");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            command,
        ])
        .creation_flags(CREATE_NO_WINDOW);
        c
    };
    for var in SCRUBBED_SHELL_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

/// Send a POSIX signal to the entire process group rooted at `pid`.
#[cfg(unix)]
pub fn signal_process_group(pid: u32, sig: i32) {
    if pid > 0 && pid <= i32::MAX as u32 {
        // SAFETY: POSIX kill(-pgid, sig) signals the entire process group created with process_group(0).
        unsafe {
            libc::kill(-(pid as i32), sig);
        }
    }
}

/// True while the process group `pid` has a member. Always false on Windows, which has no
/// process groups and cannot find a process tree once its root has exited.
pub(crate) fn process_group_exists(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the group exists; nothing is delivered.
        pid > 0 && pid <= i32::MAX as u32 && unsafe { libc::kill(-(pid as i32), 0) } == 0
    }
    #[cfg(windows)]
    {
        let _ = pid;
        false
    }
}

/// Request graceful termination (`SIGTERM`) of a process group on Unix.
pub fn terminate_process_group(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        signal_process_group(pid, libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        kill_process_tree(pid);
    }
}

/// Terminate a spawned process and its descendants cleanly across platforms.
pub fn kill_process_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        signal_process_group(pid, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Expand leading `~` or `~/` to the user's home directory when available.
pub fn expand_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    if raw == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    PathBuf::from(raw)
}

/// Returns `true` if `path`'s normal components contain `sub`'s normal components as a contiguous subsequence.
pub fn path_contains_component_subsequence(path: &Path, sub: &Path) -> bool {
    use std::path::Component;
    let path_segs: Vec<&std::ffi::OsStr> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s),
            _ => None,
        })
        .collect();
    let sub_segs: Vec<&std::ffi::OsStr> = sub
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s),
            _ => None,
        })
        .collect();
    if sub_segs.is_empty() || sub_segs.len() > path_segs.len() {
        return false;
    }
    path_segs
        .windows(sub_segs.len())
        .any(|w| w == sub_segs.as_slice())
}
