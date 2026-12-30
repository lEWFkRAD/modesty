//! Which shell commands check the work, and whether the check itself passed.
//!
//! Most checks are run through a pipe (`cargo test 2>&1 | tail -20`), and a shell reports the
//! last command of a pipe. That is `tail`, which succeeds whatever the tests did. So the
//! runner notes the check's own exit status, and [`check_result`] goes by that.

use std::path::{Path, PathBuf};

/// Starts the line that carries the exit status of a command that was piped into another.
pub const PIPED_STATUS_NOTE: &str = "[Exit status before the pipe:";

/// How a part of a command line follows the part before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Joined {
    Start,
    And,
    Or,
    Then,
    Pipe,
}

#[derive(Debug)]
struct Part {
    text: String,
    joined: Joined,
    /// Runs only if something before it failed (`a || b`), so it proves nothing by itself.
    fallback: bool,
}

/// Split a command line at `&&`, `||`, `;`, newlines and `|`, leaving quoted text whole.
fn split_parts(command: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let (mut joined, mut fallback) = (Joined::Start, false);
    let (mut single, mut double, mut escaped) = (false, false, false);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        let next = if escaped {
            escaped = false;
            None
        } else if c == '\\' && !single {
            escaped = true;
            None
        } else if c == '\'' && !double {
            single = !single;
            None
        } else if c == '"' && !single {
            double = !double;
            None
        } else if single || double {
            None
        } else if c == '&' && chars.peek() == Some(&'&') {
            chars.next();
            Some(Joined::And)
        } else if c == '|' && chars.peek() == Some(&'|') {
            chars.next();
            Some(Joined::Or)
        } else if c == '|' {
            // `|&` pipes stderr too.
            chars.next_if_eq(&'&');
            Some(Joined::Pipe)
        } else if c == ';' || c == '\n' {
            Some(Joined::Then)
        } else {
            None
        };
        let Some(next) = next else {
            text.push(c);
            continue;
        };
        if !text.trim().is_empty() {
            parts.push(Part {
                text: std::mem::take(&mut text),
                joined,
                fallback,
            });
            joined = next;
        }
        text.clear();
        match next {
            Joined::Or => fallback = true,
            Joined::Pipe => {}
            _ => fallback = false,
        }
    }
    if !text.trim().is_empty() {
        parts.push(Part {
            text,
            joined,
            fallback,
        });
    }
    parts
}

/// The words of one part, after `FOO=bar`, `env`, `nice`, `nohup` and `timeout 10`.
fn program_words(part: &str) -> Vec<&str> {
    let mut words = part.split_whitespace().peekable();
    while let Some(&word) = words.peek() {
        let assignment = word.contains('=') && !word.starts_with(['-', '/', '.']);
        if !assignment && !matches!(word, "env" | "nice" | "nohup" | "timeout") {
            break;
        }
        words.next();
        if word == "timeout" {
            words.next();
        }
    }
    words.collect()
}

fn file_name(word: &str) -> &str {
    Path::new(word)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(word)
}

/// True for a script whose name says it checks something: `check.sh`, `./run-tests.py`.
fn is_check_script(word: &str) -> bool {
    let word = word.trim_matches(['"', '\'']);
    let name = file_name(word).to_ascii_lowercase();
    let script = [".sh", ".py", ".mjs", ".cjs", ".js", ".ts", ".rb", ".pl"]
        .iter()
        .any(|ext| name.ends_with(ext));
    (script || word.starts_with("./") || word.starts_with("../"))
        && name.split(['.', '-', '_']).any(|w| {
            matches!(
                w,
                "check"
                    | "checks"
                    | "ci"
                    | "lint"
                    | "selftest"
                    | "smoke"
                    | "test"
                    | "tests"
                    | "validate"
                    | "verify"
            )
        })
}

fn is_check_part(part: &str) -> bool {
    let words = program_words(part);
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    if rest
        .iter()
        .any(|a| matches!(*a, "--help" | "-h" | "--version" | "-V"))
    {
        return false;
    }
    let sub = rest.first().copied().unwrap_or("");
    let sub2 = rest.get(1).copied().unwrap_or("");
    let has = |flags: &[&str]| rest.iter().any(|a| flags.contains(a));
    let named = match file_name(first) {
        "cargo" => matches!(
            sub,
            "test" | "check" | "clippy" | "build" | "nextest" | "fmt" | "kani"
        ),
        "pytest" | "py.test" | "vitest" | "jest" | "ctest" | "rspec" | "phpunit" | "mypy"
        | "eslint" | "flake8" | "tsc" | "tlc" => true,
        "ruff" => matches!(sub, "check" | "format"),
        "python" | "python3" => {
            (sub == "-m" && matches!(sub2, "unittest" | "pytest" | "py_compile" | "mypy"))
                || has(&["--self-test", "--test"])
        }
        "node" => has(&["--check", "--test"]),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "check" | "build")
                || (sub == "run"
                    && matches!(sub2, "test" | "check" | "build" | "lint" | "typecheck"))
        }
        "go" => matches!(sub, "test" | "vet" | "build"),
        "make" => matches!(sub, "test" | "check" | "lint" | "verify"),
        "mvn" | "gradle" | "gradlew" => matches!(sub, "test" | "check" | "verify" | "build"),
        "rustc" => has(&["--test"]),
        "swift" => sub == "test",
        "bash" | "sh" => sub == "-n",
        _ => false,
    };
    named
        || is_check_script(first)
        || (is_interpreter(first) && !sub.starts_with('-') && is_check_script(sub))
}

fn is_interpreter(word: &str) -> bool {
    matches!(
        file_name(word),
        "bash" | "bun" | "deno" | "node" | "perl" | "python" | "python3" | "ruby" | "sh" | "zsh"
    )
}

/// Returns `true` if `command` runs a genuine test, build, check, or lint verifier.
///
/// Quote-aware: ignores output commands like `echo "x; cargo test"`, short-circuited
/// fallbacks like `true || cargo test`, and `--help`/`--version` probes.
pub fn is_verification_command(command: &str) -> bool {
    split_parts(command)
        .iter()
        .any(|p| !p.fallback && is_check_part(&p.text))
}

/// True for a command that may stop reading before its input ends. The command feeding it is
/// then cut off, and fails for that reason alone.
fn may_stop_reading(part: &str) -> bool {
    let words = program_words(part);
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    let short = |letters: &[char]| {
        rest.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(letters))
    };
    match file_name(first) {
        "head" => true,
        "grep" | "egrep" | "fgrep" | "rg" => {
            short(&['q', 'm'])
                || rest
                    .iter()
                    .any(|a| *a == "--quiet" || a.starts_with("--max-count"))
        }
        "sed" | "awk" => rest.iter().any(|a| a.contains('q') || a.contains("exit")),
        _ => false,
    }
}

/// Lines that only a failed check prints. Used where its exit status is lost.
fn output_shows_failure(output: &str) -> bool {
    output.lines().any(|line| {
        let line = line.trim();
        line.starts_with("test result: FAILED")
            || line.starts_with("error: could not compile")
            || line.starts_with("error: test failed")
            || line.starts_with("npm ERR!")
            || line.starts_with("FAILED (")
            || (line.starts_with('=') && line.ends_with('=') && line.contains(" failed"))
    })
}

/// The status that `echo "text $?"` printed, read from the output.
fn echoed_status(part: &str, output: &str) -> Option<i32> {
    let words = part.trim();
    let text = words
        .strip_prefix("echo")
        .filter(|t| t.starts_with(char::is_whitespace))?;
    let text: String = text.trim().chars().filter(|c| *c != '"').collect();
    let (before, _) = text.split_once("$?")?;
    output.lines().rev().find_map(|line| {
        let digits: String = line
            .trim()
            .strip_prefix(before)?
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    })
}

/// Whether the last check in `command` passed, or `None` if nothing shows it either way.
///
/// `ok` and `output` are what the whole command returned.
pub fn check_result(command: &str, ok: bool, output: &str) -> Option<bool> {
    result_of(command, ok, output, is_check_part)
}

/// [`check_result`] for the last part that `is_check` accepts.
pub fn result_of(
    command: &str,
    ok: bool,
    output: &str,
    is_check: impl Fn(&str) -> bool,
) -> Option<bool> {
    let parts = split_parts(command);
    let check = parts
        .iter()
        .rposition(|p| !p.fallback && is_check(&p.text))?;
    let pipe_end = pipe_end(&parts, check);
    let failed_or_unknown = || output_shows_failure(output).then_some(false);

    if pipe_end > check {
        let cut_off = parts[check + 1..=pipe_end]
            .iter()
            .any(|p| may_stop_reading(&p.text));
        return match noted_status(output) {
            Some(0) if pipe_end + 1 == parts.len() => Some(true),
            Some(_) if pipe_end + 1 == parts.len() && !cut_off => Some(false),
            // PowerShell reports the program and not the filter after it, so there a pipe hides
            // nothing and no status is noted.
            None if cfg!(windows) && pipe_end + 1 == parts.len() => {
                failed_or_unknown().or(Some(ok))
            }
            _ => failed_or_unknown(),
        };
    }
    let Some(next) = parts.get(check + 1) else {
        return Some(ok);
    };
    match next.joined {
        Joined::And => Some(ok),
        Joined::Or if matches!(next.text.split_whitespace().next(), Some("exit" | "false")) => {
            Some(ok)
        }
        Joined::Then => echoed_status(&next.text, output)
            .map(|status| status == 0)
            .or_else(failed_or_unknown),
        _ => failed_or_unknown(),
    }
}

fn pipe_end(parts: &[Part], start: usize) -> usize {
    let piped = parts[start + 1..]
        .iter()
        .take_while(|p| p.joined == Joined::Pipe)
        .count();
    start + piped
}

fn noted_status(output: &str) -> Option<i32> {
    output
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix(PIPED_STATUS_NOTE))?
        .trim()
        .trim_end_matches(']')
        .parse()
        .ok()
}

/// A command whose last pipe starts with a check or a script, run so that the exit status of
/// that first command is kept. The command itself, its output and its result do not change.
pub(crate) struct PipedCheck {
    pub(crate) script: String,
    status_file: PathBuf,
    /// Commands in the last pipe, to be sure that the statuses read back belong to it.
    commands: usize,
    /// Which of them is the check.
    check: usize,
}

impl PipedCheck {
    /// `None` when there is nothing to keep, or no `bash` to keep it with.
    pub(crate) fn prepare(command: &str) -> Option<Self> {
        let parts = split_parts(command);
        let start = parts.iter().rposition(|p| p.joined != Joined::Pipe)?;
        let commands = parts.len() - start;
        let check = parts[start..]
            .iter()
            .position(|p| is_check_part(&p.text) || runs_a_script(&p.text))?;
        if check + 1 == commands || !bash_available() {
            return None;
        }
        let status_file =
            std::env::temp_dir().join(format!("modesty-status-{}", uuid::Uuid::new_v4()));
        let quoted = status_file.to_str()?.replace('\'', r"'\''");
        // Both values are read in one assignment, before anything can overwrite them. If the
        // command exits early this never runs, and the status stays unknown.
        let script = format!(
            "{command}\n__modesty_exit=$? __modesty_pipe=\"${{PIPESTATUS[*]}}\"\n\
             (umask 077; printf '%s' \"$__modesty_pipe\" > '{quoted}') 2>/dev/null\n\
             exit $__modesty_exit"
        );
        Some(Self {
            script,
            status_file,
            commands,
            check,
        })
    }

    /// The line to add to the output, once the command has ended.
    pub(crate) fn note(&self) -> Option<String> {
        let statuses = std::fs::read_to_string(&self.status_file).ok()?;
        let statuses: Vec<i32> = statuses
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        (statuses.len() == self.commands)
            .then(|| format!("{PIPED_STATUS_NOTE} {}]", statuses[self.check]))
    }
}

impl Drop for PipedCheck {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.status_file);
    }
}

/// True for `python3 x.py`, `bash x.sh` or `./x`: running it may be how a change is checked.
fn runs_a_script(part: &str) -> bool {
    let words = program_words(part);
    words
        .first()
        .is_some_and(|w| w.starts_with("./") || (is_interpreter(w) && words.len() > 1))
}

fn bash_available() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(unix)
        && *FOUND.get_or_init(|| {
            std::env::var_os("PATH")
                .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join("bash").is_file()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_scripts_count_and_mentions_of_them_do_not() {
        for command in [
            "bash check.sh",
            "cd app && ./run-tests",
            "python3 scripts/verify_desktop.py --all",
            "FOO=1 timeout 60 node tools/smoke.mjs | tail",
            "cargo fmt --all -- --check",
            "bash -n deploy.sh",
        ] {
            assert!(is_verification_command(command), "{command}");
        }
        for command in [
            "cat check.sh",
            "test -f a.txt",
            "bash -c 'rm check.sh'",
            "bash check.sh --help",
            "echo 'x; bash check.sh'",
            "true || bash check.sh",
            "python3 build_report.py",
            "bash latest.sh",
        ] {
            assert!(!is_verification_command(command), "{command}");
        }
    }

    #[test]
    fn a_result_counts_only_when_it_belongs_to_the_check() {
        let note = |n: i32| format!("some output\n{PIPED_STATUS_NOTE} {n}]");
        let cases: &[(&str, bool, String, Option<bool>)] = &[
            // On its own, or with everything after it depending on it.
            ("cargo test", true, String::new(), Some(true)),
            ("cargo test", false, String::new(), Some(false)),
            ("cargo test && ls", true, String::new(), Some(true)),
            ("cargo test || exit 1", false, String::new(), Some(false)),
            // Piped: only the noted status says anything.
            ("cargo test | tail -5", true, note(0), Some(true)),
            ("cargo test | tail -5", true, note(101), Some(false)),
            ("cargo test | grep warning", false, note(0), Some(true)),
            (
                "cargo test | tail -5",
                true,
                "ok".into(),
                cfg!(windows).then_some(true),
            ),
            // `head` cuts the check off, so a failure may be its doing. A pass is a pass.
            ("cargo test | head -5", true, note(101), None),
            ("cargo test | head -5", true, note(0), Some(true)),
            // The note is about the last pipe, so it is not about this check.
            (
                "cargo test | tail; python3 x.py | tail",
                true,
                note(0),
                None,
            ),
            // Followed by something else: read the status it printed, or do not know.
            (
                "bash check.sh; echo EXIT:$?",
                true,
                "PASS\nEXIT:0\n".into(),
                Some(true),
            ),
            (
                "bash check.sh; echo \"exit $?\"",
                true,
                "no\nexit 1\n".into(),
                Some(false),
            ),
            (
                "bash check.sh; echo $?",
                true,
                "no\n2\n".into(),
                Some(false),
            ),
            ("cargo test; ls", true, "a.txt".into(), None),
            ("cargo test | tail; echo $?", true, "0".into(), None),
            // The status is lost but the output is plain about it.
            (
                "cargo test; ls",
                true,
                "test result: FAILED. 1 passed; 2 failed".into(),
                Some(false),
            ),
            ("ls", true, String::new(), None),
        ];
        for (command, ok, output, want) in cases {
            assert_eq!(
                check_result(command, *ok, output),
                *want,
                "{command}: {output}"
            );
        }
    }
}
