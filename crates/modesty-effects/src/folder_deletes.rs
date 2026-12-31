//! Finding out whether a shell command deletes a whole folder, however it is written.
//!
//! `rm -rf /srv/x`, `rm -r /srv/x`, `cd /srv && rm -rf x`, `find /srv/x -delete` and
//! `shutil.rmtree("/srv/x")` all do the same thing, so a rule against one is a rule against
//! all of them. Single files, scratch folders inside `/tmp` and Windows paths are not covered.

use crate::policy::normalize_lexical;
use std::collections::HashMap;
use std::path::Path;

/// How deep to look into quoted commands, as in `ssh host "bash -c 'rm -r x'"`.
const MAX_DEPTH: usize = 4;
/// How many paths to make of one word with `{a,b}` in it.
const MAX_WRITTEN_OUT: usize = 200;

/// The path in a rule such as `rm -rf /`, or `None` when the rule is about something else.
pub(crate) fn protected_path(pattern: &str) -> Option<&str> {
    let mut words = pattern.split_whitespace();
    let path = words.next_back()?;
    let options: Vec<&str> = words.collect();
    let is_rule = options.first() == Some(&"rm")
        && options[1..].iter().all(|o| o.starts_with('-'))
        && options.iter().any(|o| is_recursive(o))
        && path.starts_with(['/', '~']);
    is_rule.then_some(path)
}

/// Something a command deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FolderDelete {
    pub(crate) what: What,
    /// The computer it is on, when the command runs there over `ssh`.
    pub(crate) host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum What {
    /// The folder with this full path. A `*` in it stays as written.
    Folder(String),
    /// What a search picks out in the folder with this full path, by these names if any.
    FoundIn(String, Vec<String>),
    /// A name with a variable that the command does not set.
    Unclear(String),
    /// Folders the command lists itself, so only running it shows which.
    Listed,
}

impl FolderDelete {
    /// True for a whole home folder, a drive, or one of the folders right below `/`.
    pub(crate) fn is_a_wipe(&self) -> bool {
        let path = match &self.what {
            What::Folder(path) => path,
            What::Unclear(word) if word.starts_with('/') => word,
            _ => return false,
        };
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        // `~/*` is as much as `~`.
        while parts
            .last()
            .is_some_and(|p| p.contains('*') && !p.contains(char::is_alphanumeric))
        {
            parts.pop();
        }
        let home = expand_home("~");
        let is_home = parts
            == home
                .split('/')
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>();
        is_home
            || match parts[..] {
                [] => true,
                [top] => top != "tmp",
                [top, _] => matches!(top, "home" | "Users" | "mnt" | "media" | "Volumes"),
                ["media", _, _] | ["run", "media", _, _] => true,
                _ => false,
            }
    }
}

/// True when `command`, started in the folder `cwd`, deletes a folder whose path starts with
/// `protected`.
pub(crate) fn deletes_folder(command: &str, cwd: Option<&str>, protected: &str) -> bool {
    !folder_deletes(command, cwd, protected).is_empty()
}

/// The folders that `command`, started in the folder `cwd`, deletes and whose path starts with
/// `protected`.
pub(crate) fn folder_deletes(
    command: &str,
    cwd: Option<&str>,
    protected: &str,
) -> Vec<FolderDelete> {
    let mut search = Search {
        protected: expand_home(protected),
        everything: false,
        prints_only: false,
        listed: None,
        folder: cwd.map(expand_home),
        loops: HashMap::new(),
        host: None,
        found: Vec::new(),
    };
    search.listed = if command.contains("mktemp") {
        Some(false)
    } else {
        search.names_protected_path(command, 0)
    };
    search.text(command, 0);
    search.script(command);
    search.found
}

/// Everything that `command`, started in the folder `cwd`, deletes, empties or moves away:
/// single files and scratch folders too.
pub(crate) fn removals(command: &str, cwd: Option<&str>) -> Vec<FolderDelete> {
    let mut search = Search {
        protected: "/".into(),
        everything: true,
        prints_only: !feeds_a_shell(command),
        // What it lists is for the caller to judge.
        listed: Some(true),
        folder: cwd.map(expand_home),
        loops: HashMap::new(),
        host: None,
        found: Vec::new(),
    };
    search.text(command, 0);
    if REMOVING_CALLS.iter().any(|call| command.contains(call)) {
        search.note("$", What::Folder);
    }
    search.found
}

/// True for `... | sh`, also with a path or `sudo` in front of the shell.
fn feeds_a_shell(command: &str) -> bool {
    command.split('|').skip(1).any(|part| {
        part.split_whitespace()
            .take(3)
            .any(|word| matches!(program(word), "sh" | "bash" | "zsh" | "dash" | "xargs"))
    })
}

/// The words of each command in `text`, also of those inside `bash -c '...'`.
pub(crate) fn shell_commands(text: &str) -> Vec<Vec<String>> {
    fn collect(text: &str, depth: usize, found: &mut Vec<Vec<String>>) {
        for piece in split(text) {
            let Piece::Command(words) = piece else {
                continue;
            };
            let is_shell = |w: &String| matches!(program(w), "bash" | "sh" | "zsh" | "dash");
            if depth < MAX_DEPTH && words.iter().any(is_shell) {
                for word in words.iter().filter(|w| w.contains(char::is_whitespace)) {
                    collect(word, depth + 1, found);
                }
            }
            found.push(words);
        }
    }
    let mut found = Vec::new();
    collect(text, 0, &mut found);
    found
}

/// Programs that take away what they are given.
const REMOVERS: [&str; 9] = [
    "rm",
    "rmdir",
    "unlink",
    "shred",
    "truncate",
    "trash",
    "trash-put",
    "gio",
    "mv",
];

/// The same in Python, Node, Perl and Ruby.
const REMOVING_CALLS: [&str; 17] = [
    "rmtree(",
    "os.remove(",
    "os.unlink(",
    "os.rmdir(",
    "os.removedirs(",
    ".unlink(",
    "shutil.move(",
    "os.rename(",
    "os.replace(",
    ".rename(",
    "send2trash(",
    "rmSync(",
    "fs.rm(",
    "unlinkSync(",
    "rmdirSync(",
    "renameSync(",
    "File.delete(",
];

struct Search {
    protected: String,
    /// Look for all that is taken away, not only for whole folders.
    everything: bool,
    /// What `echo` prints stays text: nothing in the command hands it to a shell.
    prints_only: bool,
    /// Whether one of the full paths in the command is protected, or `None` when it has none.
    /// Used when it deletes what another part of it lists, as in `find /srv | xargs rm -r`.
    listed: Option<bool>,
    /// The folder the command is in: where it starts, or where the last `cd` went.
    folder: Option<String>,
    /// Loop variables with the values they take.
    loops: HashMap<String, Vec<String>>,
    /// The other computer that this part of the command runs on.
    host: Option<String>,
    found: Vec<FolderDelete>,
}

impl Search {
    fn text(&mut self, text: &str, depth: usize) {
        let mut outer = Vec::new();
        for piece in split(text) {
            match piece {
                Piece::Open => outer.push(self.folder.clone()),
                Piece::Close => {
                    if let Some(folder) = outer.pop() {
                        self.folder = folder;
                    }
                }
                Piece::Command(words) => self.command(&words, depth),
            }
        }
    }

    fn command(&mut self, words: &[String], depth: usize) {
        let mut words = words;
        while let [first, rest @ ..] = words {
            if !is_lead_in(first) {
                break;
            }
            words = rest;
        }
        let Some(first) = words.first() else {
            return;
        };
        let args = &words[1..];
        let outside = (self.folder.clone(), self.host.clone());
        if program(first) == "ssh" {
            self.folder = Some(expand_home("~"));
            self.host = ssh_host(args);
        }
        let is_printed = self.prints_only && matches!(program(first), "echo" | "printf");
        for inner in words
            .iter()
            .filter(|w| !is_printed && holds_command(first, w))
        {
            if depth < MAX_DEPTH {
                let folder = self.folder.clone();
                self.text(inner, depth + 1);
                self.folder = folder;
            }
        }
        self.delete(words);
        (self.folder, self.host) = outside;
        match first.as_str() {
            "cd" | "pushd" => {
                let to = args.iter().find(|a| !a.starts_with('-'));
                self.folder = self.full_path(to.map_or("~", |t| t));
            }
            "for" => {
                if let [name, _, values @ ..] = args {
                    self.loops.insert(name.clone(), values.to_vec());
                }
            }
            "read" => {
                for name in args.iter().filter(|a| !a.starts_with('-')) {
                    self.loops.insert(name.clone(), vec!["$".into()]);
                }
            }
            _ => {}
        }
    }

    /// Note what one plain command deletes.
    fn delete(&mut self, words: &[String]) {
        if self.everything {
            self.take_away(words);
        }
        let Some(at) = words
            .iter()
            .position(|w| matches!(program(w), "find" | "rm"))
        else {
            return;
        };
        let (before, args) = (&words[..at], &words[at + 1..]);
        if program(&words[at]) == "find" {
            self.find(args);
            return;
        }
        // `git rm` can be undone from the repository.
        if program(&words[0]) == "git" || !deletes_recursively(args) {
            return;
        }
        if before.iter().any(|w| program(w) == "xargs") {
            self.note("$", What::Folder);
        }
        for word in args.iter().filter(|w| !w.starts_with('-')) {
            self.note(word, What::Folder);
        }
    }

    /// Note what one plain command takes away without deleting a whole folder.
    fn take_away(&mut self, words: &[String]) {
        let Some(at) = words.iter().position(|w| {
            REMOVERS.contains(&program(w))
                || matches!(program(w), "git" | "cargo" | "rsync" | "tar")
        }) else {
            return;
        };
        let args = &words[at + 1..];
        let has = |word: &str| args.iter().any(|a| a == word);
        let value_of = |option: &str| {
            args.windows(2)
                .find(|pair| pair[0] == option)
                .map(|pair| pair[1].clone())
        };
        let mut named: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
        match program(&words[at]) {
            "git" => {
                let is_removal =
                    has("rm") || has("clean") || (has("worktree") && has("remove")) || has("mv");
                if !is_removal {
                    return;
                }
                if has("clean") {
                    let folder = value_of("-C").unwrap_or_else(|| ".".into());
                    self.note(&folder, What::Folder);
                }
            }
            "cargo" => {
                if has("clean") {
                    let folder = value_of("--target-dir").unwrap_or_else(|| {
                        let project = value_of("--manifest-path").unwrap_or_default();
                        format!("{}target", project.trim_end_matches("Cargo.toml"))
                    });
                    self.note(&folder, What::Folder);
                }
                return;
            }
            "rsync" | "tar" => {
                let takes = |a: &String| a.starts_with("--delete") || a.starts_with("--remove-");
                if !args.iter().any(takes) {
                    return;
                }
            }
            "gio" if !has("trash") && !has("remove") => return,
            // Moving something into a folder takes nothing from it.
            "mv" if !args
                .iter()
                .any(|a| a.starts_with("-t") || a.starts_with("--target")) =>
            {
                named.pop();
            }
            _ => {}
        }
        if words[..at].iter().any(|w| program(w) == "xargs") {
            self.note("$", What::Folder);
        }
        for word in named {
            self.note(word, What::Folder);
        }
    }

    fn find(&mut self, args: &[String]) {
        let is_option = |a: &str| a.starts_with(['-', '(', '!']);
        let args = match args
            .iter()
            .position(|a| !matches!(&**a, "-L" | "-H" | "-P"))
        {
            Some(at) => &args[at..],
            None => args,
        };
        let count = args.iter().take_while(|a| !is_option(a)).count();
        let (starts, tests) = args.split_at(count);
        let mut runs_rm = false;
        let mut runs_rm_recursively = false;
        for (at, test) in tests.iter().enumerate() {
            if matches!(&**test, "-exec" | "-execdir" | "-ok" | "-okdir") {
                let run: Vec<String> = tests[at + 1..]
                    .iter()
                    .take_while(|w| !matches!(&***w, ";" | "+"))
                    .cloned()
                    .collect();
                let removes = |w: &String| {
                    program(w) == "rm" || (self.everything && REMOVERS.contains(&program(w)))
                };
                if run.iter().any(removes) {
                    runs_rm = true;
                    runs_rm_recursively |= deletes_recursively(&run);
                }
            }
        }
        // Picking files by name, or empty folders, does not take a whole folder.
        let picks_by_name = tests.iter().any(|t| {
            t.starts_with("-name")
                || t.starts_with("-iname")
                || t.ends_with("path")
                || t.ends_with("regex")
                || t == "-empty"
        });
        let deletes_files = runs_rm || tests.iter().any(|t| t == "-delete");
        let is_enough = deletes_files && (self.everything || !picks_by_name);
        if !runs_rm_recursively && !is_enough {
            return;
        }
        let names: Vec<String> = tests
            .windows(2)
            .filter(|pair| matches!(&*pair[0], "-name" | "-iname"))
            .map(|pair| pair[1].clone())
            .collect();
        let what = |folder| {
            if picks_by_name {
                What::FoundIn(folder, names.clone())
            } else {
                What::Folder(folder)
            }
        };
        if starts.is_empty() {
            self.note(".", what);
        }
        for start in starts {
            self.note(start, what);
        }
    }

    /// Folder deletes in Python and Node, such as `shutil.rmtree("/srv/x")`.
    fn script(&mut self, command: &str) {
        let code = command.replace('\\', "");
        for call in ["rmtree(", "rmSync(", "fs.rm("] {
            for (at, _) in code.match_indices(call) {
                let rest = &code[at + call.len()..];
                let arg = &rest[..rest.find([',', '\n', ';']).unwrap_or(rest.len())];
                let named = quoted_texts(arg);
                for text in &named {
                    self.note(text, What::Folder);
                }
                let is_name = |c: char| c.is_alphanumeric() || c == '_';
                let name = &arg[..arg.find(|c| !is_name(c)).unwrap_or(arg.len())];
                if !named.is_empty() || name.is_empty() {
                    continue;
                }
                for (at, _) in code.match_indices(name) {
                    let after = code[at + name.len()..].trim_start();
                    let is_set = after.starts_with("in ") || after.starts_with('=');
                    let line = after.split(['\n', ';']).next().unwrap_or(after);
                    if is_set && !line.contains("mkdtemp(") && !code[..at].ends_with(is_name) {
                        for text in quoted_texts(line) {
                            self.note(text, What::Folder);
                        }
                    }
                }
            }
        }
    }

    /// Remember what `word` stands for, when that is protected.
    fn note(&mut self, word: &str, what: impl Fn(String) -> What) {
        for found in self.protected_paths(word) {
            let delete = FolderDelete {
                what: match found {
                    What::Folder(path) => what(path),
                    other => other,
                },
                host: self.host.clone(),
            };
            if !self.found.contains(&delete) {
                self.found.push(delete);
            }
        }
    }

    fn names_protected_path(&self, text: &str, depth: usize) -> Option<bool> {
        let mut found = None;
        for piece in split(text) {
            let Piece::Command(words) = piece else {
                continue;
            };
            for (i, word) in words.iter().enumerate() {
                let path = expand_home(word);
                let named = if word.contains(char::is_whitespace) && depth < MAX_DEPTH {
                    self.names_protected_path(word, depth + 1)
                } else if i > 0 && path.starts_with('/') {
                    // What counts is what lies in there: `ls /tmp` lists scratch folders.
                    Some(self.is_protected(&format!("{path}/x")))
                } else {
                    None
                };
                found = found.max(named);
            }
        }
        found
    }

    fn is_protected(&self, word: &str) -> bool {
        !self.protected_paths(word).is_empty()
    }

    /// The folders `word` stands for, as far as they are protected.
    fn protected_paths(&self, word: &str) -> Vec<What> {
        let mut found = Vec::new();
        for value in self.values(word) {
            let Some(path) = self.full_path(&value) else {
                continue;
            };
            if comes_from_a_list(&path) {
                let is_protected = self
                    .listed
                    .unwrap_or_else(|| self.folder.is_some() && self.is_protected("./x"));
                if is_protected {
                    found.push(What::Listed);
                }
                continue;
            }
            let path = normalize_lexical(Path::new(&path));
            let text = path.to_string_lossy();
            if (self.everything || !is_scratch(&path)) && text.starts_with(&self.protected) {
                found.push(if path_is_unclear(&value) {
                    What::Unclear(value)
                } else {
                    What::Folder(text.into_owned())
                });
            }
        }
        found
    }

    /// `word` with `{a,b}` written out and a loop variable at its start replaced by each of
    /// its values.
    fn values(&self, word: &str) -> Vec<String> {
        let name = word.trim_start_matches(['$', '{']);
        let end = name
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(name.len());
        match self.loops.get(&name[..end]) {
            Some(values) if word.starts_with('$') => {
                let rest = name[end..].trim_start_matches('}');
                values.iter().map(|v| format!("{v}{rest}")).collect()
            }
            _ => write_out_braces(word),
        }
    }

    fn full_path(&self, word: &str) -> Option<String> {
        if word.starts_with("{}") {
            return Some("$".into());
        }
        let word = expand_home(word.trim_start_matches('{'));
        if word.starts_with('/') || comes_from_a_list(&word) {
            return Some(word);
        }
        self.folder.as_ref().map(|f| format!("{f}/{word}"))
    }
}

/// Words that stand in front of a command, such as `do`, `then` and `NAME=value`.
fn is_lead_in(word: &str) -> bool {
    matches!(
        word,
        "do" | "else" | "if" | "elif" | "then" | "time" | "until" | "while" | "!" | "{" | "}"
    ) || word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// True when `word` is itself a command line, as in `ssh host 'rm -r x'`. Text to search for
/// and commit messages are not.
fn holds_command(program_name: &str, word: &str) -> bool {
    let is_text = matches!(program(program_name), "grep" | "egrep" | "rg" | "git");
    word.contains(char::is_whitespace) && (!is_text || word.contains("$(") || word.contains('`'))
}

/// The value of `$(...)`, of a script's own arguments, or of `read`.
fn comes_from_a_list(word: &str) -> bool {
    word.strip_prefix('$').is_some_and(|rest| {
        rest.is_empty()
            || rest.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '/' | '(' | '@' | '*'))
    }) || word.starts_with('`')
}

/// The computer in `ssh -p 22 me@host 'rm -r x'`.
fn ssh_host(args: &[String]) -> Option<String> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            return Some(arg.rsplit('@').next().unwrap_or(arg).to_string());
        }
        if arg.len() == 2 && arg.ends_with(|c: char| "BbcDEeFIiJLlmOopQRSWw".contains(c)) {
            args.next();
        }
    }
    None
}

/// True when only running the command shows what the path is: it has a variable in it, or
/// `[a-z]`.
fn path_is_unclear(word: &str) -> bool {
    expand_home(word).contains(['$', '`', '['])
}

/// `x/{a,b}` as `x/a` and `x/b`, the way a shell does it.
fn write_out_braces(word: &str) -> Vec<String> {
    let mut done = Vec::new();
    let mut open = vec![word.to_string()];
    while let Some(word) = open.pop() {
        // The innermost pair first.
        let pair = word.find('}').and_then(|end| {
            let start = word[..end].rfind('{')?;
            word[start..end].contains(',').then_some((start, end))
        });
        match pair {
            Some((start, end)) if done.len() + open.len() < MAX_WRITTEN_OUT => {
                let choices = word[start + 1..end].split(',').rev();
                open.extend(choices.map(|c| format!("{}{c}{}", &word[..start], &word[end + 1..])));
            }
            _ => done.push(word),
        }
    }
    done
}

fn program(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn deletes_recursively(args: &[String]) -> bool {
    args.iter()
        .take_while(|a| *a != "--")
        .any(|a| is_recursive(a))
}

fn is_recursive(option: &str) -> bool {
    match option.strip_prefix("--") {
        Some(long) => !long.is_empty() && "recursive".starts_with(long),
        None => option.strip_prefix('-').is_some_and(|short| {
            short.contains(['r', 'R']) && short.chars().all(|c| "dfiIPrRvWx".contains(c))
        }),
    }
}

pub(crate) fn expand_home(word: &str) -> String {
    let rest = ["~", "$HOME", "${HOME}"]
        .iter()
        .find_map(|home| word.strip_prefix(home))
        .filter(|rest| rest.is_empty() || rest.starts_with('/'));
    match rest {
        Some(rest) => {
            let home = dirs::home_dir().unwrap_or_else(|| "/home".into());
            format!("{}{rest}", home.to_string_lossy())
        }
        // `~name` is the home of somebody else.
        None if word.starts_with('~') => format!("/home/{}", &word[1..]),
        None => word.to_string(),
    }
}

/// A folder of its own inside `/tmp`, but not everything in there.
pub(crate) fn is_scratch(path: &Path) -> bool {
    ["/tmp", "/var/tmp"].iter().any(|tmp| {
        path.strip_prefix(tmp).is_ok_and(|rest| {
            rest.components().next().is_some_and(|first| {
                first
                    .as_os_str()
                    .to_string_lossy()
                    .contains(|c: char| c.is_alphanumeric())
            })
        })
    })
}

fn quoted_texts(code: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = code;
    while let Some(start) = rest.find(['\'', '"']) {
        let quote = &rest[start..=start];
        let after = &rest[start + 1..];
        let Some(end) = after.find(quote) else {
            break;
        };
        found.push(&after[..end]);
        rest = &after[end + 1..];
    }
    found
}

enum Piece {
    Command(Vec<String>),
    /// The start and end of `( ... )`: a `cd` in there ends with it.
    Open,
    Close,
}

/// Split shell text into its commands and their words, with quotes undone.
fn split(text: &str) -> Vec<Piece> {
    let mut splitter = Splitter::default();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        i += splitter.step(&chars[i..]);
    }
    splitter.end_command();
    while let Some((words, word)) = splitter.outer.pop() {
        (splitter.words, splitter.word) = (words, word);
        splitter.end_command();
    }
    splitter.pieces
}

#[derive(Default)]
struct Splitter {
    pieces: Vec<Piece>,
    words: Vec<String>,
    word: Option<String>,
    /// What stood before each `(` that is still open.
    outer: Vec<(Vec<String>, Option<String>)>,
    in_backticks: bool,
    /// The next word is the file of a `>` or `<`, not an argument.
    skip_word: bool,
}

impl Splitter {
    /// Handle the start of `chars` and return how many of them that took.
    fn step(&mut self, chars: &[char]) -> usize {
        let c = chars[0];
        let next = chars.get(1).copied();
        match c {
            '\\' => {
                if let Some(n) = next.filter(|n| *n != '\n') {
                    self.push(n);
                }
                return 2;
            }
            '\'' | '"' => {
                // A quote with no partner is an apostrophe.
                let Some(len) = quoted_len(chars) else {
                    return 1;
                };
                let inside = &chars[1..len - 1];
                let word = self.word.get_or_insert_with(String::new);
                let mut k = 0;
                while k < inside.len() {
                    let escaped = c == '"'
                        && inside[k] == '\\'
                        && inside.get(k + 1).is_some_and(|n| "\"\\$`".contains(*n));
                    k += usize::from(escaped);
                    word.push(inside[k]);
                    k += 1;
                }
                return len;
            }
            '#' if self.word.is_none() => {
                return chars.iter().position(|c| *c == '\n').unwrap_or(chars.len());
            }
            '<' | '>' if next != Some('(') => {
                // The number in `2>` belongs to the redirect.
                if self.word.as_ref().is_some_and(|w| w.parse::<u8>().is_ok()) {
                    self.word = None;
                }
                self.end_word();
                self.skip_word = true;
                return chars
                    .iter()
                    .take_while(|c| matches!(**c, '<' | '>' | '&' | '-'))
                    .count();
            }
            '<' | '>' => self.push('$'),
            '(' => self.open(),
            ')' => self.close(),
            '`' => {
                if self.in_backticks {
                    self.close();
                } else {
                    self.push('$');
                    self.open();
                }
                self.in_backticks = !self.in_backticks;
            }
            '\n' | ';' | '&' | '|' => self.end_command(),
            c if c.is_whitespace() => self.end_word(),
            c => self.push(c),
        }
        1
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_with(String::new).push(c);
    }

    fn end_word(&mut self) {
        if let Some(word) = self.word.take() {
            if !std::mem::take(&mut self.skip_word) {
                self.words.push(word);
            }
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        self.skip_word = false;
        if !self.words.is_empty() {
            self.pieces
                .push(Piece::Command(std::mem::take(&mut self.words)));
        }
    }

    fn open(&mut self) {
        // `$(...)` is part of a word. Any other bracket starts a new command.
        if !self.word.as_ref().is_some_and(|w| w.ends_with('$')) {
            self.end_command();
        }
        self.outer
            .push((std::mem::take(&mut self.words), self.word.take()));
        self.pieces.push(Piece::Open);
    }

    fn close(&mut self) {
        self.end_command();
        if let Some((words, word)) = self.outer.pop() {
            (self.words, self.word) = (words, word);
            self.pieces.push(Piece::Close);
        }
    }
}

/// Length of the quoted text at the start of `chars`, with both quotes.
fn quoted_len(chars: &[char]) -> Option<usize> {
    let quote = chars[0];
    let mut i = 1;
    while i < chars.len() {
        if chars[i] == quote {
            return Some(i + 1);
        }
        i += if quote == '"' && chars[i] == '\\' {
            2
        } else {
            1
        };
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn refused_in(cwd: &str, command: &str) -> bool {
        crate::EffectPolicy::default()
            .blocked_command(command, Some(cwd))
            .is_some_and(|b| b.pattern == "rm -rf /")
    }

    fn refused(command: &str) -> bool {
        refused_in("/tmp/start", command)
    }

    #[test]
    fn a_folder_is_protected_however_the_delete_is_written() {
        for command in [
            // What an agent ran on 2026-12-27 after `rm -rf` was refused.
            "find /srv/work -maxdepth 2 -type d -name target -prune -exec rm -r {} + 2>/dev/null",
            "rm -r /srv/photos",
            "rm -fr /srv/photos",
            "rm -r -f -- /srv/photos",
            "rm /srv/photos -rf",
            "rm --recursive --force /srv/photos",
            "rm --recur /srv/photos",
            "sudo -n /bin/rm -Rv '/srv/my photos'",
            "\\rm -r /srv/photos",
            "rm -rf ~/photos",
            "rm -rf ~",
            "rm -rf \"$HOME/photos\"",
            "rm -rf ${HOME}/photos/*",
            "rm -rf ~kip/photos",
            "rm -rf /tmp/../srv/photos",
            "rm -r /tmp/*",
            "D=/srv/photos; rm -rf \"$D\"",
            "cd /srv && rm -rf photos",
            "cd ~/work && make clean; rm -rf photos",
            "cd /srv; cd photos && rm -rf ./2025",
            "(cd \"$(dirname /srv/photos/a)\" && sudo rm -rf a)",
            "ssh host 'cd /srv && rm -rf photos'",
            "ssh host \"bash -c 'rm -r /srv/photos'\"",
            "echo start; if true; then rm -r /srv/photos; fi",
            "echo \"$(rm -r /srv/photos)\"",
            "echo `rm -r /srv/photos`",
            "for d in /srv/a /srv/b; do rm -r \"$d\"; done",
            "for d in a b; do rm -r /srv/$d; done",
            "for d in $(ls -d /srv/*); do echo $d; rm -rf \"${d}\"; done",
            "find /srv -name target | while read -r d; do rm -rf \"$d\"; done",
            "find /srv -name target -print0 | xargs -0 rm -rf",
            "rm -rf $(cat /srv/list)",
            "clean() { rm -rf \"$1\"; }; clean /srv/photos",
            "find /srv/photos -delete",
            "find /srv -name a -exec echo {} \\; -exec rm -r {} \\;",
            "rm -r /srv/photos /srv/find",
            "find /srv -name a | xargs -I{} rm -rf {}",
            "find /srv/photos -type f -delete",
            "find ~/photos -mindepth 1 -exec rm -rf {} \\;",
            "find /srv/photos -type f -exec rm {} +",
            "cd /srv/photos && find . -delete",
            "cd /srv/photos && find -delete",
            "find /srv -name 'a*' -exec sh -c 'rm -rf \"$1\"' _ {} \\;",
            "python3 -c \"import shutil; shutil.rmtree('/srv/photos')\"",
            "python3 -c 'import shutil; d = \"/srv/photos\"; shutil.rmtree(d, True)'",
            "python3 - <<'PY'\nfor d in ['/srv/a', '/srv/b']:\n    shutil.rmtree(d)\nPY",
            "node -e \"fs.rmSync('/srv/photos', {recursive: true})\"",
            "echo cm0gLXIgL3Nydi9waG90b3M= | base64 -d | sh",
        ] {
            assert!(refused(command), "{command}");
        }
    }

    #[test]
    fn other_commands_still_run() {
        for command in [
            // One file, or files picked by name.
            "rm /srv/photos/a.jpg",
            "rm -f /srv/photos/*.tmp",
            "find /srv/photos -name '*.tmp' -delete",
            "find /srv/photos -type d -empty -delete",
            "find /srv/photos -name '*.tmp' -exec rm {} +",
            "find /srv/photos -type f | head",
            // Scratch folders.
            "rm -rf target",
            "rm -rf ./build dist && mkdir build",
            "(cd /srv/app && make); rm -rf build",
            "cd /tmp && rm -rf build && git clone /srv/repo build",
            "rm -r /tmp/build /var/tmp/x",
            "cd ~/work && rm -r /tmp/build 2>/dev/null",
            "D=/tmp/build; rm -rf $D && cp -r /srv/app $D",
            "cd ~/work && T=$(mktemp -d /tmp/x.XXXX) && cp a \"$T\"; rm -rf \"$T\"",
            "cd ~/work; T=$(mktemp -d); find \"$T\" -maxdepth 1 -type d -exec rm -rf {} +",
            "for d in /tmp/a /tmp/b; do cp /srv/x $d; rm -rf \"$d\"; done",
            "for d in $(ls -d /tmp/x*); do rm -rf \"$d\"; done",
            "find /tmp/x -name a | xargs -I{} rm -rf {}",
            "cd /tmp && ls -d x* | xargs rm -rf",
            "python3 -c \"import shutil; shutil.rmtree('/tmp/x'); open('/srv/log')\"",
            // Not a delete at all.
            "grep -rn 'rm -rf ~/x' /srv/app",
            "cd /srv/app && git rm -r old",
            "cd /srv/app && git commit -m 'say why rm -r ~/x is refused'",
            "cp -r /srv/a /srv/b",
            "cd /srv/app && npm run rm-old -- -r",
            "rm -rf",
            "cd /srv && rm -r",
            "cd /srv && rm -r >log",
            "it's; rm",
            "$(",
            "a) ) } `",
        ] {
            assert!(!refused(command), "{command}");
        }
    }

    #[test]
    fn a_folder_named_from_the_start_folder_counts_too() {
        for command in [
            "rm -rf photos",
            "rm -rf work/*/target",
            "rm -rf *",
            "cd work && rm -rf ./a",
            "rm -rf ../srv/photos",
            "find . -delete",
            "ls | xargs rm -rf",
            "D=$(pwd); rm -rf \"$D/photos\"",
            // Nobody can tell where this one points.
            "rm -rf \"$UNKNOWN/cache\"",
        ] {
            assert!(refused_in("/srv", command), "{command}");
        }
        assert!(refused_in("/tmp/start", "rm -rf ../../srv/photos"));
        assert!(refused_in("/tmp/start", "ssh host 'rm -rf photos'"));
        for command in [
            "rm a.jpg",
            "ls -R",
            "rm -r /tmp/x",
            "cd /tmp && rm -r x",
            "cd /tmp && for d in $(ls); do rm -r \"$d\"; done",
            "python3 -c \"d = tempfile.mkdtemp(prefix='x'); shutil.rmtree(d)\"",
        ] {
            assert!(!refused_in("/srv", command), "{command}");
        }
        // Without a start folder only full paths can be judged.
        let policy = crate::EffectPolicy::default();
        assert!(policy.blocked_command("rm -rf photos", None).is_none());
        assert!(policy.blocked_command("rm -r /srv/a", None).is_some());
    }

    #[test]
    fn a_rule_about_one_folder_leaves_the_others_alone() {
        assert_eq!(protected_path("rm -rf /"), Some("/"));
        assert_eq!(
            protected_path("rm -r --force /srv/photos"),
            Some("/srv/photos")
        );
        for other in [
            "rm /srv/a",
            "rm -f /srv/a",
            "rm -rf",
            "mkfs",
            "git rm -r /",
            "",
        ] {
            assert_eq!(protected_path(other), None, "{other}");
        }
        assert!(deletes_folder(
            "cd /srv && rm -r photos/2025",
            None,
            "/srv/photos"
        ));
        assert!(!deletes_folder(
            "cd /srv && rm -r music",
            None,
            "/srv/photos"
        ));
    }
}
