//! Tells shell commands that only read from commands that may change or send something.
//!
//! The loop guard lets a read run again when its result may have changed. That must never
//! apply to a command that sends, deletes or writes, so this list fails closed: a command is
//! a read only if every part of it is known to be one.

use super::policy::{is_env_assignment, parse_shell_segment, split_shell_segments};

/// Programs that only read, whatever their arguments.
const READERS: &[&str] = &[
    "[",
    "[[",
    "basename",
    "cat",
    "cd",
    "cksum",
    "cmp",
    "column",
    "cut",
    "df",
    "diff",
    "dig",
    "dirname",
    "du",
    "echo",
    "egrep",
    "false",
    "fgrep",
    "file",
    "free",
    "grep",
    "head",
    "id",
    "jq",
    "ls",
    "lsblk",
    "lscpu",
    "lsof",
    "md5sum",
    "netstat",
    "nl",
    "pgrep",
    "pidof",
    "ping",
    "printf",
    "ps",
    "pwd",
    "readlink",
    "realpath",
    "rg",
    "sha256sum",
    "sleep",
    "ss",
    "stat",
    "tac",
    "tail",
    "test",
    "tr",
    "true",
    "uname",
    "uptime",
    "wait",
    "wc",
    "which",
    "whoami",
];

/// ssh options that take a value and only affect the connection.
const SSH_VALUE_OPTIONS: &[&str] = &["-i", "-J", "-l", "-o", "-p"];
const SSH_FLAGS: &[&str] = &["-4", "-6", "-T", "-n", "-q", "-t", "-tt"];

/// True only when every part of `command` is known to read, or is a test, build or lint run,
/// which leaves the work itself alone.
pub(crate) fn is_read_only_shell_cmd(command: &str) -> bool {
    // Substitutions hide a command inside an argument.
    if ["$(", "`", "<(", ">("].iter().any(|s| command.contains(s)) {
        return false;
    }
    let segments = split_shell_segments(command);
    !segments.is_empty() && segments.iter().all(|seg| segment_only_reads(seg))
}

/// True for a read that waits first, such as `sleep 30; tail build.log`.
pub(crate) fn is_waiting_shell_cmd(command: &str) -> bool {
    command.contains("sleep") && is_read_only_shell_cmd(command) && {
        let words: Vec<&str> = command
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '"' | '\''))
            .collect();
        words.contains(&"sleep")
    }
}

fn segment_only_reads(segment: &str) -> bool {
    let segment = segment
        .replace("2>&1", " ")
        .replace(">&2", " ")
        .replace("&>/dev/null", " ");
    // Any `&` left puts something in the background, and what follows it is another command.
    if segment.contains('&') {
        return false;
    }
    // One part at a time: `cargo test && git push` is a check and then a push.
    if crate::scopes::is_verification_command(&segment) {
        return true;
    }
    let parsed = parse_shell_segment(&segment);
    if parsed.redirect_targets.iter().any(|t| t != "/dev/null") {
        return false;
    }
    let words: Vec<&str> = parsed.words.iter().map(String::as_str).collect();
    words_only_read(&words)
}

fn words_only_read(words: &[&str]) -> bool {
    let mut words = words;
    while let Some((first, rest)) = words.split_first() {
        if matches!(
            *first,
            "do" | "else" | "if" | "then" | "time" | "until" | "while" | "!"
        ) || is_env_assignment(first)
        {
            words = rest;
        } else {
            break;
        }
    }
    let Some((first, args)) = words.split_first() else {
        return true;
    };
    let has = |flags: &[&str]| args.iter().any(|a| flags.contains(a));
    let starts = |prefixes: &[&str]| {
        args.iter()
            .any(|a| prefixes.iter().any(|p| a.starts_with(p)))
    };
    let sub = args.iter().find(|a| !a.starts_with('-')).copied();
    let reads = match first.rsplit('/').next().unwrap_or(first) {
        "for" => true,
        "done" | "fi" => args.is_empty(),
        "date" => !args.iter().any(|a| short_flag_has(a, "s")) && !starts(&["--set"]),
        "hostname" => args.is_empty(),
        "command" => args.first() == Some(&"-v"),
        "sort" => !args.iter().any(|a| short_flag_has(a, "o")) && !starts(&["--output"]),
        "uniq" => args.iter().filter(|a| !a.starts_with('-')).count() <= 1,
        "find" => !starts(&["-delete", "-exec", "-ok", "-fprint", "-fls"]),
        "awk" | "gawk" => !args.iter().any(|a| {
            a.contains("system") || a.contains('>') || a.contains('|') || a.starts_with("-i")
        }),
        // Only line printing: other sed scripts can write files or run commands.
        "sed" => {
            args.first() == Some(&"-n")
                && args.get(1).is_some_and(|script| {
                    script
                        .chars()
                        .all(|c| c.is_ascii_digit() || matches!(c, ',' | '$' | 'p' | ';' | ' '))
                })
                && !args[2..].iter().any(|a| a.starts_with('-'))
        }
        "journalctl" => !starts(&["--vacuum", "--rotate", "--flush", "--sync", "--relinquish"]),
        "systemctl" => sub.is_some_and(|s| {
            matches!(
                s,
                "cat"
                    | "is-active"
                    | "is-enabled"
                    | "is-failed"
                    | "list-timers"
                    | "list-units"
                    | "show"
                    | "status"
            )
        }),
        "docker" | "podman" => {
            sub.is_some_and(|s| matches!(s, "images" | "inspect" | "logs" | "ps"))
        }
        "nvidia-smi" => args
            .iter()
            .all(|a| a.starts_with("--query") || a.starts_with("--format") || *a == "-L"),
        "git" => git_only_reads(args),
        "curl" => curl_only_reads(args),
        "ssh" => ssh_only_reads(args),
        "timeout" => args.split_first().is_some_and(|(limit, rest)| {
            limit.starts_with(|c: char| c.is_ascii_digit())
                && !rest.is_empty()
                && words_only_read(rest)
        }),
        name => READERS.contains(&name) && !(name == "rg" && has_prefix(args, "--pre")),
    };
    reads && !has(&["--exec"])
}

fn has_prefix(args: &[&str], prefix: &str) -> bool {
    args.iter().any(|a| a.starts_with(prefix))
}

/// True when `arg` is a cluster of short options (`-sSo`) that holds one of `letters`.
fn short_flag_has(arg: &str, letters: &str) -> bool {
    arg.strip_prefix('-')
        .is_some_and(|a| !a.starts_with('-') && a.contains(|c| letters.contains(c)))
}

fn git_only_reads(args: &[&str]) -> bool {
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "-C" => rest = tail.get(1..).unwrap_or(&[]),
            "--no-pager" => rest = tail,
            _ => break,
        }
    }
    rest.split_first().is_some_and(|(sub, args)| {
        matches!(
            *sub,
            "blame"
                | "describe"
                | "diff"
                | "log"
                | "ls-files"
                | "ls-remote"
                | "merge-base"
                | "rev-list"
                | "rev-parse"
                | "show"
                | "status"
        ) && !has_prefix(args, "--output")
            && !has_prefix(args, "--ext-diff")
            && !has_prefix(args, "--upload-pack")
    })
}

fn curl_only_reads(args: &[&str]) -> bool {
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if matches!(arg, "-o" | "--output") {
            if args.next() != Some("/dev/null") {
                return false;
            }
            continue;
        }
        // `-X`, `-d`, `-F` and `-T` send; `-o`, `-O`, `-D` and `-c` write files; `-K` reads
        // more options from a file.
        if short_flag_has(arg, "XdFToODcK") {
            return false;
        }
        let long_ok = matches!(
            arg,
            "--compressed"
                | "--connect-timeout"
                | "--fail"
                | "--head"
                | "--header"
                | "--insecure"
                | "--location"
                | "--max-time"
                | "--retry"
                | "--show-error"
                | "--silent"
                | "--write-out"
        );
        if arg.starts_with("--") && !long_ok {
            return false;
        }
    }
    true
}

fn ssh_only_reads(args: &[&str]) -> bool {
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        if SSH_FLAGS.contains(flag) {
            rest = tail;
        } else if SSH_VALUE_OPTIONS.contains(flag) {
            // `-o ProxyCommand=…` and `-o LocalCommand=…` run a program here.
            if tail
                .first()
                .is_none_or(|v| v.to_ascii_lowercase().contains("command"))
            {
                return false;
            }
            rest = &tail[1..];
        } else {
            break;
        }
    }
    match rest {
        [host, remote @ ..] => {
            !host.starts_with('-')
                && !remote.is_empty()
                && is_read_only_shell_cmd(&remote.join(" "))
        }
        [] => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_reads_are_reads() {
        for command in [
            "cat a.txt | grep -c ready",
            "cd /srv/app && git -C . status -sb && git log --oneline -5",
            "ls -la 2>/dev/null; df -h ~ 2>&1 | tail -1",
            "curl -fsS -m 5 -o /dev/null -w '%{http_code}' http://127.0.0.1:8790/health",
            "systemctl --user status modesty.service",
            "sleep 30; tail -n 3 build.log",
            "ssh -o BatchMode=yes onyx 'ps aux | head -5; uptime'",
            "for i in 1 2 3; do sleep 5; pgrep build; done",
            "timeout 10 curl -s http://127.0.0.1/health",
            "sed -n '10,20p' src/main.rs",
            "find . -name '*.log' -mmin -5",
            "cd app && cargo test --offline 2>&1 | tail -20",
        ] {
            assert!(is_read_only_shell_cmd(command), "{command}");
        }
    }

    #[test]
    fn anything_that_writes_sends_or_is_unknown_is_not_a_read() {
        for command in [
            "",
            "git push origin main",
            "cargo test && git push",
            "cargo test; ./deploy.sh",
            "cargo test & ./deploy.sh",
            "git -C repo commit -m x",
            "git branch -D old",
            "curl -X POST http://host/send",
            "curl -sXPOST http://host/send",
            "curl -d a=b http://host/send",
            "curl --json '{}' http://host/send",
            "curl -s http://host/a -o a.bin",
            "cat a > b",
            "cat a >b",
            "echo hi >> notes.md",
            "cat a & rm b",
            "ls $(rm b)",
            "echo `rm b`",
            "cat a | tee b",
            "ls | xargs rm",
            "find . -name x -delete",
            "find . -exec rm {} ;",
            "sed -i 's/a/b/' f",
            "sed -n 'w out' f",
            "awk '{print > \"f\"}' a",
            "sort -o a a",
            "date -s 12:00",
            "hostname other",
            "systemctl --user restart modesty.service",
            "nvidia-smi -pl 300",
            "ssh onyx",
            "ssh onyx 'rm -rf build'",
            "ssh onyx 'cat a; systemctl restart b'",
            "ssh -o ProxyCommand=evil onyx uptime",
            "ssh -L 80:a:80 onyx uptime",
            "timeout 10 git push",
            "sudo cat a",
            "python3 send.py",
            "./deploy.sh",
            "mail -s hi a@b",
        ] {
            assert!(!is_read_only_shell_cmd(command), "{command}");
        }
    }

    #[test]
    fn a_wait_is_a_read_that_sleeps() {
        assert!(is_waiting_shell_cmd("sleep 30; tail -n 3 build.log"));
        assert!(is_waiting_shell_cmd("ssh onyx 'sleep 20; tail build.log'"));
        assert!(!is_waiting_shell_cmd("grep sleeping a.log"));
        assert!(!is_waiting_shell_cmd("sleep 5 && git push"));
        assert!(!is_waiting_shell_cmd("python3 poll.py; sleep 5"));
    }
}
