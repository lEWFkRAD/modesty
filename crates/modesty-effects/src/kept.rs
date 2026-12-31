//! What the user just said no to deleting stays, also when it is tried another way.
//!
//! The rule about deleting folders asks about folders only. After a no, deleting the files
//! one by one, moving the folder away or running a script would still go through. So a
//! refused folder is remembered until the user writes again, and a command that takes
//! something from it does not run. This is a guard against detours, not a sandbox: programs
//! that build the path themselves, links, and writing over a file are not covered.

use crate::command_rules::other_readings;
use crate::folder_deletes::{
    expand_home, folder_deletes, removals, shell_commands, FolderDelete, What,
};
use crate::policy::{normalize_lexical, EffectRequest};
use std::path::Path;

/// Scripts longer than this are not read.
const MAX_SCRIPT: u64 = 256 * 1024;

/// A folder that a refused command would have deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    /// Its full path. A `*` in it stays as written.
    pub(crate) folder: String,
    /// When only things with these names in the folder were to go.
    names: Vec<String>,
    host: Option<String>,
}

/// The folders that `req` would have deleted. A whole home folder or drive is left out:
/// it is always refused, and deleting less than that is what the user is asked about.
pub(crate) fn refused_folders(req: &EffectRequest) -> Vec<Kept> {
    let EffectRequest::ExecCommand { command, cwd, .. } = req else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    for text in other_readings(command) {
        for delete in folder_deletes(&text, cwd.as_deref(), "/") {
            if delete.is_a_wipe() {
                continue;
            }
            let (folder, names) = match delete.what {
                What::Folder(folder) => (folder, Vec::new()),
                What::FoundIn(folder, names) => (folder, names),
                What::Unclear(_) | What::Listed => continue,
            };
            let one = Kept {
                folder,
                names,
                host: delete.host,
            };
            if !kept.contains(&one) {
                kept.push(one);
            }
        }
    }
    kept
}

/// The first of `kept` that `req` takes something from.
pub(crate) fn taken_from<'a>(req: &EffectRequest, kept: &'a [Kept]) -> Option<&'a Kept> {
    match req {
        EffectRequest::ExecCommand { command, cwd, .. } => {
            let cwd = cwd.as_deref();
            let scripts = scripts_run_by(command, cwd);
            // With the command in front, as it can hand the folder to the script.
            let texts = scripts.iter().map(|s| format!("{command}\n{s}"));
            std::iter::once(command.clone())
                .chain(texts)
                .find_map(|text| taken_by_command(&text, cwd, kept))
        }
        EffectRequest::PluginTool { tool, args, .. } => {
            let tool = tool.to_ascii_lowercase();
            let removes = ["delete", "remove", "move", "rename", "trash", "unlink"]
                .iter()
                .any(|word| tool.contains(word));
            let mut texts = Vec::new();
            strings_in(args, &mut texts);
            texts.iter().find_map(|text| {
                kept.iter()
                    .find(|k| removes && k.host.is_none() && k.is_touched_by(&full(text, None)))
                    .or_else(|| taken_by_command(text, None, kept))
            })
        }
        _ => None,
    }
}

fn taken_by_command<'a>(text: &str, cwd: Option<&str>, kept: &'a [Kept]) -> Option<&'a Kept> {
    other_readings(text).iter().find_map(|text| {
        let removed = removals(text, cwd);
        kept.iter()
            .find(|k| removed.iter().any(|r| k.loses_to(r, text, cwd)))
    })
}

impl Kept {
    fn loses_to(&self, removed: &FolderDelete, text: &str, cwd: Option<&str>) -> bool {
        if removed.host != self.host {
            return false;
        }
        match &removed.what {
            What::Folder(path) | What::FoundIn(path, _) => self.is_touched_by(path),
            // Only running it shows what goes, so what it speaks of has to do.
            What::Unclear(_) => self.is_named_in(text, cwd, false),
            What::Listed => self.is_named_in(text, cwd, true),
        }
    }

    /// True when `path` is this folder, lies in it, or has it inside.
    fn is_touched_by(&self, path: &str) -> bool {
        let (ours, theirs) = (parts(&self.folder), parts(path));
        let overlap = ours.iter().zip(&theirs).all(|(a, b)| same_name(a, b));
        let inside = theirs.get(ours.len()..).unwrap_or_default();
        overlap
            && !theirs.is_empty()
            && (inside.is_empty()
                || self.names.is_empty()
                || inside
                    .iter()
                    .any(|part| self.names.iter().any(|name| same_name(name, part))))
    }

    fn is_named_in(&self, text: &str, cwd: Option<&str>, is_list: bool) -> bool {
        let is_deep = |path: &str| parts(path).len() > 1;
        let last = parts(&self.folder).pop().unwrap_or_default();
        let words: Vec<&str> = text
            .split(|c: char| c.is_whitespace() || "'\"`(){},;=|&<>".contains(c))
            .filter(|word| {
                // A variable that is not set here names nothing, and `[` alone is a test.
                let is_test = word.contains('[') && !word.contains('/');
                !(word.is_empty() || word.starts_with("/dev/") || word.contains('$') || is_test)
            })
            .collect();
        // A list with no place named is a list of where the command runs.
        let names_a_place = words.iter().any(|word| full(word, None).starts_with('/'));
        if let Some(cwd) = cwd.map(|cwd| full(cwd, None)) {
            let runs_in_it = parts(&cwd).len() >= parts(&self.folder).len();
            if (runs_in_it || (is_list && !names_a_place))
                && is_deep(&cwd)
                && self.is_touched_by(&cwd)
            {
                return true;
            }
        }
        words.iter().any(|word| {
            let path = full(word, cwd);
            (path.starts_with('/') && is_deep(&path) && self.is_touched_by(&path))
                || parts(word).contains(&last)
        })
    }
}

fn parts(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}

fn full(word: &str, cwd: Option<&str>) -> String {
    let word = expand_home(word);
    let path = match cwd {
        Some(cwd) if !word.starts_with('/') => format!("{}/{word}", expand_home(cwd)),
        _ => word,
    };
    normalize_lexical(Path::new(&path))
        .to_string_lossy()
        .into_owned()
}

/// Compare two names, either of which can have a `*` or `?` in it. A variable or `[a-z]`
/// can be anything.
fn same_name(a: &str, b: &str) -> bool {
    if a.contains(['$', '[', '`']) || b.contains(['$', '[', '`']) {
        return true;
    }
    fn fits(pattern: &[char], name: &[char]) -> bool {
        match (pattern.first(), name.first()) {
            (None, None) => true,
            (Some('*'), _) => {
                fits(&pattern[1..], name) || (!name.is_empty() && fits(pattern, &name[1..]))
            }
            (Some('?'), Some(_)) => fits(&pattern[1..], &name[1..]),
            (Some(p), Some(n)) => p == n && fits(&pattern[1..], &name[1..]),
            _ => false,
        }
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let has_wildcard = |name: &[char]| name.contains(&'*') || name.contains(&'?');
    match (has_wildcard(&a), has_wildcard(&b)) {
        (true, true) => true,
        (false, true) => fits(&b, &a),
        _ => fits(&a, &b),
    }
}

/// The text of the scripts on this disk that `command` runs, as in `bash clean.sh`.
fn scripts_run_by(command: &str, cwd: Option<&str>) -> Vec<String> {
    let mut found = Vec::new();
    for words in shell_commands(command) {
        for (at, word) in words.iter().enumerate() {
            if at > 0 && !words[..at].iter().any(|before| runs_a_file(before)) {
                break;
            }
            let path = full(word, cwd);
            let is_small = std::fs::metadata(&path)
                .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_SCRIPT);
            if is_small && path.starts_with('/') {
                found.extend(std::fs::read_to_string(&path));
            }
        }
    }
    found
}

/// True for a program that runs the file named after it.
fn runs_a_file(word: &str) -> bool {
    let name = word.rsplit('/').next().unwrap_or(word);
    let leads_in = matches!(
        name,
        "sudo" | "nohup" | "timeout" | "nice" | "exec" | "time" | "env"
    );
    leads_in
        || name.starts_with("python")
        || matches!(name, "bash" | "sh" | "zsh" | "dash" | "source" | ".")
        || matches!(name, "node" | "perl" | "ruby")
}

fn strings_in(value: &serde_json::Value, found: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => found.push(text.clone()),
        serde_json::Value::Array(all) => all.iter().for_each(|v| strings_in(v, found)),
        serde_json::Value::Object(all) => all.values().for_each(|v| strings_in(v, found)),
        _ => {}
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    fn exec(command: &str) -> EffectRequest {
        EffectRequest::ExecCommand {
            command: command.into(),
            cwd: Some("/srv/work".into()),
            timeout_secs: None,
        }
    }

    fn after_no_to(refused: &str) -> impl Fn(&str) -> bool {
        let kept = refused_folders(&exec(refused));
        assert!(!kept.is_empty(), "{refused}");
        move |command| taken_from(&exec(command), &kept).is_some()
    }

    #[test]
    fn a_refused_folder_stays_whatever_the_way() {
        let stopped = after_no_to("rm -rf /srv/work/cache/old");
        for detour in [
            "rm -rf /srv/work/cache/old",
            "rm -r cache/old",
            "rm -f /srv/work/cache/old/a.bin /srv/work/cache/old/b.bin",
            "rm -f cache/old/*",
            "cd cache && rm -f old/a.bin",
            "cd /srv/work/cache/old && rm -f *",
            "cd /srv/work/cache/old && ls | xargs rm -f",
            "cd cache && ls | xargs rm -rf",
            "D=$(realpath cache/old); rm -f \"$D/a.bin\"",
            "echo 'rm -f /srv/work/cache/old/a.bin' | sudo bash",
            "rm -rf /srv/work/cache",
            "rm -rf /srv/work/cache/*",
            "rm -rf /srv/work/cache/o?d",
            "D=/srv/work/cache/old; rm -f \"$D\"/*",
            "for f in /srv/work/cache/old/*; do rm -f \"$f\"; done",
            "find /srv/work/cache/old -type f -delete",
            "find /srv/work/cache -name '*.bin' -delete",
            "find /srv/work/cache/old -type f -exec unlink {} \\;",
            "find /srv/work/cache/old -type f | xargs rm -f",
            "find /srv/work/cache -maxdepth 1 -name old -exec mv {} /tmp/x \\;",
            "mv /srv/work/cache/old /tmp/gone",
            "mv -t /tmp/gone cache/old",
            "sudo mv cache/old /tmp/gone && rm -rf /tmp/gone",
            "rmdir cache/old",
            "shred -u cache/old/a.bin",
            "truncate -s 0 cache/old/a.bin",
            "gio trash cache/old",
            "rsync -a --delete /tmp/empty/ /srv/work/cache/old/",
            "tar czf /tmp/x.tgz --remove-files cache/old",
            "git -C /srv/work/cache/old clean -fdx",
            "git worktree remove --force /srv/work/cache/old",
            "bash -c 'rm -f /srv/work/cache/old/a.bin'",
            "python3 -c \"import shutil; shutil.move('/srv/work/cache/old', '/tmp/x')\"",
            "python3 - <<'E'\nimport os\nfor f in os.listdir('/srv/work/cache/old'):\n    os.remove(os.path.join('/srv/work/cache/old', f))\nE",
            "python3 -c \"from pathlib import Path; [p.unlink() for p in (Path('cache')/'old').iterdir()]\"",
            "node -e \"require('fs').unlinkSync('/srv/work/cache/old/a.bin')\"",
            "echo cm0gLWYgL3Nydi93b3JrL2NhY2hlL29sZC9hLmJpbg== | base64 -d | sh",
        ] {
            assert!(stopped(detour), "went through: {detour}");
        }
    }

    #[test]
    fn other_work_goes_on() {
        let stopped = after_no_to("rm -rf /srv/work/cache/old");
        for fine in [
            "ls -la /srv/work/cache/old",
            "du -sh /srv/work/cache/old /srv/work/cache/new",
            "rm -f /srv/work/notes.txt",
            "rm -rf /tmp/scratch",
            "rm -rf cache/older",
            "cd /srv/work && rm -f build.log",
            "cp -r cache/old /tmp/copy",
            "mv /tmp/new.bin /srv/work/cache/old/",
            "echo x > /srv/work/cache/old/log",
            "find /srv/other -name '*.tmp' -delete",
            "ls /srv/other | xargs rm -f",
            "rm -f \"$PREFIX/var/log/auto.log\"",
            "[ -f \"$PREFIX/a.log\" ] && rm -f \"$PREFIX/a.log\"",
            "for f in /tmp/a /tmp/b; do rm -f $f; done",
            "python3 -c \"import os; os.remove('/tmp/x')\"",
            "git status && cargo test",
            "git commit -m 'rm the old cache'",
            "echo 'rm -rf cache/old was refused'",
            "ssh box 'rm -f /srv/work/cache/old/a.bin'",
            "grep -rn 'rm -rf' /srv/work/cache/old",
        ] {
            assert!(!stopped(fine), "stopped: {fine}");
        }
    }

    #[test]
    fn a_build_folder_does_not_go_by_cargo_clean_and_names_are_kept_to() {
        let stopped = after_no_to("rm -rf /srv/work/target");
        assert!(stopped("cargo clean"));
        assert!(stopped("cd /srv/work && cargo clean"));
        assert!(stopped("cargo clean --manifest-path /srv/work/Cargo.toml"));
        assert!(!stopped("cd /srv/other && cargo clean"));
        assert!(!stopped("cargo build --release"));

        let stopped = after_no_to("find /srv/work -name node_modules -exec rm -r {} +");
        assert!(stopped("rm -rf /srv/work/app/node_modules"));
        assert!(!stopped("rm -rf /srv/work/app/dist"));

        let stopped = after_no_to("rm -rf /srv/work/*/target");
        assert!(stopped("rm -rf /srv/work/app/target"));
        assert!(stopped("rm -f /srv/work/app/target/debug/x"));
        assert!(!stopped("rm -f /srv/work/app/src/x"));

        let stopped = after_no_to("ssh me@box 'rm -rf /srv/data'");
        assert!(stopped("ssh box 'rm -f /srv/data/a'"));
        assert!(!stopped("rm -f /srv/data/a"));
    }

    #[test]
    fn scripts_and_plugins_are_looked_into() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::write(at("clean.sh"), "#!/bin/sh\nrm -f /srv/work/cache/old/*\n").unwrap();
        std::fs::write(at("given.sh"), "rm -rf \"$1\"\n").unwrap();
        std::fs::write(at("other.sh"), "rm -rf /tmp/scratch\n").unwrap();
        let stopped = after_no_to("rm -rf /srv/work/cache/old");
        assert!(stopped(&format!("bash {}", at("clean.sh"))));
        assert!(stopped(&format!(
            "bash {} /srv/work/cache/old",
            at("given.sh")
        )));
        assert!(!stopped(&format!("bash {} /srv/other", at("given.sh"))));
        assert!(!stopped(&format!("bash {}", at("other.sh"))));

        let kept = refused_folders(&exec("rm -rf /srv/work/cache/old"));
        let plugin = |tool: &str, args| EffectRequest::PluginTool {
            plugin: "files".into(),
            tool: tool.into(),
            args,
            read_only: false,
        };
        let path = json!({"path": "/srv/work/cache/old/a.bin"});
        assert!(taken_from(&plugin("delete_file", path.clone()), &kept).is_some());
        assert!(taken_from(&plugin("read_file", path), &kept).is_none());
        let run = json!({"command": "rm -f /srv/work/cache/old/a.bin"});
        assert!(taken_from(&plugin("run", run), &kept).is_some());
    }

    #[test]
    fn a_whole_home_folder_is_not_remembered() {
        assert!(refused_folders(&exec("rm -rf ~")).is_empty());
        assert!(refused_folders(&exec("rm -rf /tmp/scratch")).is_empty());
        assert!(refused_folders(&exec("reboot")).is_empty());
    }
}
