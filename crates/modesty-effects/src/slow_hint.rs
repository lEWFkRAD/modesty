//! Hints added to a slow `terminal` result, so the model stops spending wall
//! time on fixed sleeps and on recursive searches of huge folders.

use std::sync::OnceLock;

/// A fixed sleep shorter than this is not worth a hint.
const MIN_FIXED_SLEEP_SECS: u64 = 10;
/// A recursive search that finishes sooner than this is fine as it is.
const SLOW_SEARCH_SECS: u64 = 15;

/// Text to append to the result of `command`, which ran for `elapsed_secs`
/// (or was killed at its timeout), or `None` when nothing about it was slow
/// in a way the model can avoid.
pub(crate) fn slow_command_hint(
    command: &str,
    elapsed_secs: u64,
    timed_out: bool,
    rg_available: bool,
) -> Option<String> {
    let tokens = shell_tokens(command);
    let mut hints: Vec<String> = Vec::new();

    let slept = fixed_sleep_secs(&tokens);
    if slept >= MIN_FIXED_SLEEP_SECS && elapsed_secs >= MIN_FIXED_SLEEP_SECS && !has_loop(&tokens) {
        hints.push(format!(
            "{slept}s of this call was a fixed `sleep`. To wait for something, poll it so the call returns as soon as it is ready: `timeout 120 bash -c 'until <check>; do sleep 1; done'`."
        ));
    }

    if timed_out || elapsed_secs >= SLOW_SEARCH_SECS {
        let took = if timed_out {
            "hit the timeout".to_string()
        } else {
            format!("took {elapsed_secs}s")
        };
        if has_recursive_grep(&tokens) {
            hints.push(if rg_available {
                format!(
                    "this recursive `grep` {took}. `rg` is installed and much faster (it skips .git, hidden and ignored files). Name the folders to search instead of the whole home folder."
                )
            } else {
                format!(
                    "this recursive `grep` {took}. Name the folders to search instead of the whole home folder, and use `--include` / `--exclude-dir`."
                )
            });
        } else if tokens.iter().any(|t| is_program(t, "find")) {
            hints.push(format!(
                "this `find` {took}. Start it in a narrower folder or add `-maxdepth`."
            ));
        }
    }

    if hints.is_empty() {
        None
    } else {
        Some(format!("[Hint: {}]", hints.join(" Also, ")))
    }
}

/// True when `rg` is on `PATH`. Looked up once for the life of the process.
pub(crate) fn rg_on_path() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        std::env::var_os("PATH")
            .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join("rg").is_file()))
    })
}

fn shell_tokens(command: &str) -> Vec<&str> {
    command
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '{' | '}'))
        .filter(|t| !t.is_empty())
        .collect()
}

fn is_program(token: &str, name: &str) -> bool {
    token == name || token.rsplit('/').next() == Some(name) && token.starts_with('/')
}

/// Seconds of plain `sleep N` in the command (`N` may end in `s`, `m` or `h`).
fn fixed_sleep_secs(tokens: &[&str]) -> u64 {
    let mut total = 0.0f64;
    for pair in tokens.windows(2) {
        if !is_program(pair[0], "sleep") {
            continue;
        }
        let arg = pair[1];
        let (number, unit) = match arg.chars().last() {
            Some('s') => (&arg[..arg.len() - 1], 1.0),
            Some('m') => (&arg[..arg.len() - 1], 60.0),
            Some('h') => (&arg[..arg.len() - 1], 3600.0),
            _ => (arg, 1.0),
        };
        if let Ok(n) = number.parse::<f64>() {
            if n.is_finite() && n > 0.0 {
                total += n * unit;
            }
        }
    }
    total as u64
}

/// A loop already polls, so its sleeps are not fixed waits.
fn has_loop(tokens: &[&str]) -> bool {
    tokens
        .iter()
        .any(|t| matches!(*t, "until" | "while" | "for"))
}

fn has_recursive_grep(tokens: &[&str]) -> bool {
    tokens.iter().enumerate().any(|(i, t)| {
        is_program(t, "grep")
            && tokens[i + 1..]
                .iter()
                .take_while(|flag| flag.starts_with('-'))
                .any(|flag| {
                    matches!(*flag, "--recursive" | "--dereference-recursive")
                        || (!flag.starts_with("--") && flag.contains(['r', 'R']))
                })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_fixed_sleep_gets_the_polling_hint() {
        let hint = slow_command_hint("sleep 45; pgrep -af protax26", 45, false, true)
            .expect("a 45 s sleep is worth a hint");
        assert!(
            hint.contains("45s of this call was a fixed `sleep`"),
            "{hint}"
        );
        assert!(hint.contains("until <check>"), "{hint}");
    }

    #[test]
    fn sleeps_add_up_and_units_count() {
        assert_eq!(
            fixed_sleep_secs(&shell_tokens("sleep 2; x; sleep 1m && /bin/sleep 0.5")),
            62
        );
    }

    #[test]
    fn a_short_sleep_or_a_polling_loop_gets_no_hint() {
        assert_eq!(
            slow_command_hint("sleep 2; multipass list", 12, false, true),
            None
        );
        assert_eq!(
            slow_command_hint(
                "for i in $(seq 1 20); do curl -s localhost:9177/health && break; sleep 10; done",
                130,
                false,
                true
            ),
            None
        );
    }

    #[test]
    fn a_quick_command_gets_no_hint() {
        assert_eq!(
            slow_command_hint("grep -rn ontology ~/modesty", 1, false, true),
            None
        );
        assert_eq!(
            slow_command_hint("cargo test --workspace --quiet", 110, false, true),
            None
        );
    }

    #[test]
    fn a_slow_recursive_grep_is_pointed_at_rg_when_it_is_installed() {
        let cmd = "grep -rni --exclude-dir=.git -E 'ontology' ~/modesty ~/fleet ~/Notes";
        let with_rg = slow_command_hint(cmd, 108, false, true).expect("slow grep");
        assert!(with_rg.contains("took 108s"), "{with_rg}");
        assert!(with_rg.contains("`rg` is installed"), "{with_rg}");
        let without_rg = slow_command_hint(cmd, 108, false, false).expect("slow grep");
        assert!(!without_rg.contains("rg"), "{without_rg}");
        assert!(without_rg.contains("--exclude-dir"), "{without_rg}");
    }

    #[test]
    fn a_grep_that_timed_out_is_hinted_whatever_the_clock_says() {
        let hint = slow_command_hint(
            "grep -rl 'GET or POST only' ~ --include='*.py'",
            0,
            true,
            true,
        )
        .expect("timed out grep");
        assert!(hint.contains("hit the timeout"), "{hint}");
    }

    #[test]
    fn a_plain_grep_or_another_programs_r_flag_is_not_recursive() {
        assert!(!has_recursive_grep(&shell_tokens(
            "grep -n -oE 'x' file.py | sort -r"
        )));
        assert!(!has_recursive_grep(&shell_tokens(
            "grep --exclude-dir=.git foo file"
        )));
        assert!(has_recursive_grep(&shell_tokens(
            "/usr/bin/grep -riIl proseries ~"
        )));
        assert!(has_recursive_grep(&shell_tokens("grep --recursive foo .")));
    }

    #[test]
    fn a_slow_find_is_told_to_narrow() {
        let hint = slow_command_hint("find ~ -maxdepth 9 -iname '*ontology*'", 55, false, true)
            .expect("slow find");
        assert!(hint.contains("this `find` took 55s"), "{hint}");
    }

    #[test]
    fn a_sleep_and_a_slow_search_give_one_hint_line() {
        let hint = slow_command_hint("sleep 20; grep -r foo ~", 60, false, true).expect("both");
        assert!(hint.starts_with("[Hint: 20s of this call"), "{hint}");
        assert!(
            hint.contains(" Also, this recursive `grep` took 60s"),
            "{hint}"
        );
        assert!(hint.ends_with(']'), "{hint}");
    }
}
