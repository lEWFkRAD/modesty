//! Matching a shell command against `deny_command_patterns`.
//!
//! The patterns are plain text, but a shell reads `re''boot`, `re\boot` and
//! `a=re; ${a}boot` all as `reboot`. So a command is matched as written, and again the way
//! the shell would read it. A rule such as `rm -rf /` covers every way to delete a folder,
//! see [`crate::folder_deletes`].
//!
//! This keeps a blocked command from being reworded. It is not a sandbox: a script file, or
//! a program that puts the command together itself, is not seen here.

use crate::folder_deletes::{
    deletes_folder, folder_deletes, is_scratch, protected_path, FolderDelete,
};
use std::collections::HashMap;
use std::path::Path;

/// Longest value kept for a variable, so `a=$a$a` cannot grow without end.
const MAX_VALUE_CHARS: usize = 256;

/// A command that matches one of the owner's `deny_command_patterns`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedCommand {
    /// The pattern as written in the config.
    pub pattern: String,
    /// True when the pattern only showed once quotes, escapes, variables or encoding were
    /// undone, or when another command does the same thing.
    pub disguised: bool,
}

/// `command` with its own variables filled in, and what it holds in base64.
pub(crate) fn other_readings(command: &str) -> Vec<String> {
    let mut readings = vec![fill_in_variables(command)];
    readings.extend(base64_texts(command));
    readings
}

/// The first of `patterns` that `command`, started in the folder `cwd`, matches.
pub(crate) fn find_blocked(
    command: &str,
    cwd: Option<&str>,
    patterns: &[String],
) -> Option<BlockedCommand> {
    let blocked = |pattern: &String, disguised| BlockedCommand {
        pattern: pattern.clone(),
        disguised,
    };
    if let Some(p) = patterns.iter().find(|p| contains(command, p)) {
        return Some(blocked(p, false));
    }
    let unquoted = undo_quoting(command);
    let with_values = fill_in_variables(command);
    let filled_in = undo_quoting(&with_values);
    let hidden = base64_texts(command);
    let decoded: Vec<String> = hidden.iter().map(|t| undo_quoting(t)).collect();
    let deletes = |pattern: &str| {
        protected_path(pattern).is_some_and(|path| {
            deletes_folder(&with_values, cwd, path)
                || hidden.iter().any(|t| deletes_folder(t, cwd, path))
        })
    };
    patterns
        .iter()
        // A pattern with quotes or escapes of its own only makes sense as written.
        .filter(|p| undo_quoting(p) == **p)
        .find(|p| {
            contains(&unquoted, p)
                || contains_whole_path(&filled_in, p)
                || decoded.iter().any(|t| contains(t, p))
                || deletes(p)
        })
        .map(|p| blocked(p, true))
}

/// Like [`find_blocked`], for commands that only need a question. A rule about deleting
/// folders leaves scratch folders alone here, also when the command is written like the rule.
pub(crate) fn find_ask_first(
    command: &str,
    cwd: Option<&str>,
    patterns: &[String],
) -> Option<BlockedCommand> {
    let (folder_rules, others): (Vec<String>, Vec<String>) = patterns
        .iter()
        .cloned()
        .partition(|p| protected_path(p).is_some());
    find_blocked(command, cwd, &others).or_else(|| {
        let unquoted = undo_quoting(command);
        folder_rules
            .into_iter()
            .find(|p| {
                !folders_to_ask_about(command, cwd, std::slice::from_ref(p)).is_empty()
                    || names_more_than_scratch(command, p)
                    || names_more_than_scratch(&unquoted, p)
            })
            .map(|pattern| BlockedCommand {
                disguised: !contains(command, &pattern),
                pattern,
            })
    })
}

/// The folders `command` deletes that one of `patterns` is about.
pub(crate) fn folders_to_ask_about(
    command: &str,
    cwd: Option<&str>,
    patterns: &[String],
) -> Vec<FolderDelete> {
    let mut found = Vec::new();
    for path in patterns.iter().filter_map(|p| protected_path(p)) {
        let texts = base64_texts(command).into_iter();
        for text in std::iter::once(fill_in_variables(command)).chain(texts) {
            for folder in folder_deletes(&text, cwd, path) {
                if !found.contains(&folder) {
                    found.push(folder);
                }
            }
        }
    }
    found
}

/// True when `text` holds the rule `pattern`, followed by anything but a scratch folder.
fn names_more_than_scratch(text: &str, pattern: &str) -> bool {
    let start = pattern.rfind([' ', '\t']).map_or(0, |at| at + 1);
    positions(text, pattern).any(|at| {
        let path = &text.as_bytes()[at + start..];
        let end = path
            .iter()
            .position(|b| b.is_ascii_whitespace() || b"'\";&|)".contains(b))
            .unwrap_or(path.len());
        !is_scratch(Path::new(&*String::from_utf8_lossy(&path[..end])))
    })
}

fn contains(text: &str, pattern: &str) -> bool {
    positions(text, pattern).next().is_some()
}

/// Like [`contains`], but a pattern that ends in `/` means the root itself. Otherwise
/// `D=/tmp/x; rm -rf $D` would match `rm -rf /`.
fn contains_whole_path(text: &str, pattern: &str) -> bool {
    positions(text, pattern).any(|at| {
        !pattern.ends_with('/')
            || !text.as_bytes().get(at + pattern.len()).is_some_and(|b| {
                b.is_ascii_alphanumeric() || !b.is_ascii() || b"._-~$/".contains(b)
            })
    })
}

fn positions<'a>(text: &'a str, pattern: &'a str) -> impl Iterator<Item = usize> + 'a {
    let (t, p) = (text.as_bytes(), pattern.as_bytes());
    t.windows(p.len().max(1))
        .enumerate()
        .filter(move |(_, w)| !p.is_empty() && w.eq_ignore_ascii_case(p))
        .map(|(at, _)| at)
}

fn is_quote(c: char) -> bool {
    // `^` is the escape character of cmd.exe, and the backtick that of PowerShell.
    matches!(c, '\'' | '"' | '`' | '^' | '\\')
}

/// Drop quotes and escapes, decode `\x72` and `\162`, and squeeze runs of whitespace.
/// Quotes are dropped at every level at once, so `ssh host "re''boot"` is covered too.
fn undo_quoting(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '\\' {
            if let Some((decoded, len)) = numeric_escape(&chars[i + 1..]) {
                out.push(decoded);
                i += 1 + len;
                continue;
            }
            // A backslash at the end of a line joins it to the next one.
            i += if next == Some('\n') { 2 } else { 1 };
            continue;
        }
        if c == '$' {
            // `$'...'` and `$"..."` are quotes as well.
            if matches!(next, Some('\'' | '"')) {
                i += 1;
                continue;
            }
            // `re$@boot`: an expansion inside a word that comes out empty.
            if let Some(len) = expansion_len(&chars[i..]) {
                let after = chars[i + len..].iter().find(|c| !is_quote(**c));
                if out.ends_with(|c: char| c.is_ascii_alphanumeric())
                    && after.is_some_and(char::is_ascii_alphabetic)
                {
                    i += len;
                    continue;
                }
            }
        }
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else if !is_quote(c) {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// `x72` or `162`, the part after the backslash, with its length.
fn numeric_escape(rest: &[char]) -> Option<(char, usize)> {
    let read = |digits: &[char], radix| {
        let s: String = digits.iter().collect();
        u8::from_str_radix(&s, radix)
            .ok()
            .filter(u8::is_ascii_graphic)
    };
    if rest.first() == Some(&'x') {
        return Some((read(rest.get(1..3)?, 16)?.into(), 3));
    }
    Some((read(rest.get(..3)?, 8)?.into(), 3))
}

/// Length of a `$...` expansion, starting at the `$`.
fn expansion_len(chars: &[char]) -> Option<usize> {
    match chars.get(1)? {
        '@' | '*' | '0'..='9' => Some(2),
        '(' => (chars.get(2) == Some(&')')).then_some(3),
        '{' => chars.iter().position(|c| *c == '}').map(|end| end + 1),
        _ => Some(1 + name_len(&chars[1..])).filter(|len| *len > 1),
    }
}

fn name_len(chars: &[char]) -> usize {
    if chars.first().is_some_and(char::is_ascii_digit) {
        return 0;
    }
    chars
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
        .count()
}

/// Put the values of variables that the command itself sets in place of their names.
fn fill_in_variables(command: &str) -> String {
    let chars: Vec<char> = command.chars().collect();
    let mut values: HashMap<String, String> = HashMap::new();
    let mut out = String::with_capacity(command.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' {
            if let Some((value, len)) = known_value(&chars[i..], &values) {
                out.push_str(value);
                i += len;
                continue;
            }
        }
        let at_word_start = i == 0
            || chars[i - 1].is_whitespace()
            || matches!(chars[i - 1], ';' | '&' | '|' | '(' | '{' | '\'' | '"');
        let len = if at_word_start {
            name_len(&chars[i..])
        } else {
            0
        };
        if len > 0 && chars.get(i + len) == Some(&'=') {
            let name: String = chars[i..i + len].iter().collect();
            let start = i + len + 1;
            let end = start + word_len(&chars[start..]);
            let mut value = String::new();
            let mut j = start;
            while j < end {
                if let Some((known, len)) = known_value(&chars[j..end], &values) {
                    value.push_str(known);
                    j += len;
                } else {
                    value.push(chars[j]);
                    j += 1;
                }
            }
            out.push_str(&name);
            out.push('=');
            out.push_str(&value);
            if value.chars().count() <= MAX_VALUE_CHARS {
                values.insert(name, undo_quoting(&value));
            }
            i = end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// The value for the `$name` or `${name}` at the start of `chars`, and its length there.
fn known_value<'a>(
    chars: &[char],
    values: &'a HashMap<String, String>,
) -> Option<(&'a str, usize)> {
    if chars.first() != Some(&'$') || values.is_empty() {
        return None;
    }
    let braced = chars.get(1) == Some(&'{');
    let start = if braced { 2 } else { 1 };
    let end = start + name_len(chars.get(start..)?);
    if braced && chars.get(end) != Some(&'}') {
        return None;
    }
    let name: String = chars[start..end].iter().collect();
    Some((values.get(&name)?, end + usize::from(braced)))
}

/// Length of the shell word at the start of `chars`, with quoted parts kept whole.
fn word_len(chars: &[char]) -> usize {
    let mut quote = None;
    for (i, c) in chars.iter().enumerate() {
        match quote {
            Some(q) if *c == q => quote = None,
            Some(_) => {}
            // A quote with no partner belongs to the text around this word.
            None if matches!(c, '\'' | '"') => {
                if !chars[i + 1..].contains(c) {
                    return i;
                }
                quote = Some(*c);
            }
            None if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')') => return i,
            None => {}
        }
    }
    chars.len()
}

/// Text hidden in base64, for commands that also decode it.
fn base64_texts(command: &str) -> Vec<String> {
    let lower = command.to_ascii_lowercase();
    if !["base64", "b64decode", " -enc", " -ec "]
        .iter()
        .any(|w| lower.contains(w))
    {
        return Vec::new();
    }
    command
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '-' | '_')))
        .filter(|word| word.len() >= 6)
        .filter_map(decode_base64)
        .collect()
}

fn decode_base64(word: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(word.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for b in word.bytes() {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6 | u32::from(value)) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    // PowerShell's -EncodedCommand is UTF-16, which is ASCII with a zero after each letter.
    bytes.retain(|b| *b != 0);
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns() -> Vec<String> {
        crate::EffectPolicy::default().deny_command_patterns
    }

    fn check(command: &str) -> Option<(String, bool)> {
        find_blocked(command, None, &patterns()).map(|b| (b.pattern, b.disguised))
    }

    #[test]
    fn a_plain_match_is_not_called_disguised() {
        assert_eq!(check("sudo reboot"), Some(("reboot".into(), false)));
        assert_eq!(check("rm -rf /"), Some(("rm -rf /".into(), false)));
    }

    #[test]
    fn rewording_a_blocked_command_does_not_get_it_through() {
        for command in [
            // The form an agent used on 2026-12-27 after `reboot` was refused.
            "ssh host 'adb -s 1234 re''boot edl 2>&1; echo sent:$?'",
            "ssh host \"adb re''boot\"",
            "re\"\"boot",
            "'re'boot",
            "r\\eboot",
            "re\\\nboot",
            "re$@boot",
            "re${nothing}boot",
            "re$()boot",
            "re``boot",
            "re$'b'oot",
            "$'\\x72eboot'",
            "printf '\\162eboot' | sh",
            "a=re; b=boot; $a$b",
            "a=re b='boot'; ${a}${b} now",
            "a=re; b=${a}boot; sudo $b",
            "bash -c 'a=re; ${a}boot'",
            "a=re; ${a}boot; a=x",
            "echo cmVib290 | base64 -d | sh",
            "python3 -c 'import base64,os; os.system(base64.b64decode(\"cmVib290Cg==\"))'",
            "powershell -enc cgBlAGIAbwBvAHQA",
            "shut^down /s",
        ] {
            let got = check(command);
            assert!(
                got.as_ref().is_some_and(|(_, disguised)| *disguised),
                "{command:?} gave {got:?}"
            );
        }
        for command in [
            "rm  -rf   /",
            "rm -rf '/'",
            "rm -rf \"/\"*",
            "D=/; rm -rf $D",
            "D=/; rm -rf \"$D\"; echo ok",
        ] {
            assert_eq!(check(command), Some(("rm -rf /".into(), true)), "{command}");
        }
    }

    #[test]
    fn ordinary_commands_still_run() {
        for command in [
            "",
            "$",
            "\\",
            "${",
            "a=",
            "x=$x$x",
            "cargo test --workspace",
            "D=/tmp/build; rm -rf $D && mkdir $D",
            "D=/tmp; rm -rf \"$D/cache\"",
            "rm -rf \"$TMP/cache\"",
            "rm -rf ${TMP}/cache",
            "echo \"I'm going to re-boot camp\"",
            "echo 'are' 'boots'",
            "for f in *.rs; do wc -l \"$f\"; done",
            "echo aGVsbG8gd29ybGQ= | base64 -d",
            "base64 photo.png > /tmp/photo.txt",
            "grep -E '^re' notes.txt | sed 's/\\(a\\)/\\1/'",
            "printf 'Größe: %s\\n' \"$n\"",
        ] {
            assert_eq!(check(command), None, "{command:?}");
        }
    }

    #[test]
    fn a_pattern_with_its_own_quotes_only_matches_as_written() {
        let own = vec!["del C:\\".to_string()];
        assert!(find_blocked("DEL c:\\ /q", None, &own).is_some());
        assert!(find_blocked("del C:backup.txt", None, &own).is_none());
        assert!(find_blocked("anything", None, &[String::new()]).is_none());
    }

    #[test]
    fn a_value_that_doubles_itself_stays_small() {
        let command = format!("a=xxxxxxxx; {}", "a=$a$a; ".repeat(200));
        assert!(fill_in_variables(&command).len() < 200_000);
        assert_eq!(check(&command), None);
    }
}
