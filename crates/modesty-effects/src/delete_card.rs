//! The question the owner sees before a command deletes folders: which ones, and how big.

use crate::folder_deletes::{expand_home, FolderDelete, What};
use crate::hooks::glob_match;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long to spend on measuring. A huge folder is then shown as "more than" what was
/// counted.
const MEASURE_FOR: Duration = Duration::from_millis(1500);
const MAX_SHOWN: usize = 12;
/// A `*` that matches more than this is not followed further.
const MAX_MATCHES: usize = 2000;

/// A question about deleting folders, for apps that lay it out themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteCard {
    /// For example `Delete 3 folders, 12 GB?`.
    pub title: String,
    pub items: Vec<DeleteItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteItem {
    pub name: String,
    /// The size, or a remark. Empty when there is nothing to say.
    pub detail: String,
}

impl DeleteCard {
    /// The same as text, for apps that only show the summary.
    pub(crate) fn text(&self, command: &str) -> String {
        let mut text = self.title.clone();
        for DeleteItem { name, detail } in &self.items {
            text.push_str(&format!("\n- {name}"));
            if !detail.is_empty() {
                text.push_str(&format!(" ({detail})"));
            }
        }
        text.push_str(&format!("\n\nCommand: {}", command.trim()));
        text
    }
}

/// Looks at the disk, so call it from a thread that may wait.
pub(crate) fn describe(deletes: &[FolderDelete]) -> DeleteCard {
    let until = Instant::now() + MEASURE_FOR;
    let mut items = Vec::new();
    let mut total = Size::default();
    let mut all_known = true;
    let mut there = 0;
    for FolderDelete { what, host } in deletes {
        let (name, detail) = match (what, host) {
            (What::Folder(path), None) => {
                let found = if path.contains(['*', '?']) {
                    matches(path)
                } else {
                    vec![PathBuf::from(path)]
                };
                if found.is_empty() {
                    items.push(item(short(path), "nothing there now"));
                }
                for path in found {
                    let detail = match measure(&path, until) {
                        Some(_) if path.is_symlink() => "only a link".to_string(),
                        Some(size) => {
                            there += 1;
                            total.bytes += size.bytes;
                            total.is_all &= size.is_all;
                            size.to_string()
                        }
                        None => "not there now".to_string(),
                    };
                    items.push(item(short(&path.to_string_lossy()), &detail));
                }
                continue;
            }
            (What::Folder(path), Some(_)) => (short(path), String::new()),
            (What::FoundIn(path, names), _) => {
                let names: Vec<String> = names.iter().map(|n| format!("\"{n}\"")).collect();
                let detail = match names.is_empty() {
                    true => "only what a search finds in there".to_string(),
                    false => format!("only what is called {} in there", names.join(" or ")),
                };
                (short(path), detail)
            }
            (What::Unclear(word), _) => (
                word.clone(),
                "the command does not say where that is".to_string(),
            ),
            (What::Listed, _) => (
                "Folders from a list".to_string(),
                "the command makes the list itself".to_string(),
            ),
        };
        all_known = false;
        items.push(match host {
            Some(host) => item(format!("{host}: {name}"), &detail),
            None => item(name, &detail),
        });
    }
    let size = if all_known && total.bytes > 0 {
        format!(", {total}")
    } else {
        String::new()
    };
    let is_search = |d: &FolderDelete| matches!(d.what, What::FoundIn(..) | What::Listed);
    let count = if there > 0 { there } else { items.len() };
    let title = if deletes.iter().any(is_search) || (!all_known && count > 1) {
        "Delete these folders?".to_string()
    } else if count == 1 {
        format!("Delete this folder{size}?")
    } else {
        format!("Delete {count} folders{size}?")
    };
    if items.len() > MAX_SHOWN {
        let more = items.len() - (MAX_SHOWN - 1);
        items.truncate(MAX_SHOWN - 1);
        items.push(item(format!("and {more} more"), ""));
    }
    DeleteCard { title, items }
}

fn item(name: String, detail: &str) -> DeleteItem {
    DeleteItem {
        // A line break in a name must not look like another folder.
        name: name.replace(char::is_control, "?"),
        detail: detail.to_string(),
    }
}

/// `path` with the home folder written as `~`.
fn short(path: &str) -> String {
    match path.strip_prefix(&expand_home("~")) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// The paths that a shell would put in place of `pattern`.
fn matches(pattern: &str) -> Vec<PathBuf> {
    let mut found = vec![PathBuf::from("/")];
    for part in pattern.split('/').filter(|p| !p.is_empty()) {
        if !part.contains(['*', '?']) {
            found = found
                .into_iter()
                .map(|p| p.join(part))
                .filter(|p| p.symlink_metadata().is_ok())
                .collect();
            continue;
        }
        let mut next = Vec::new();
        for entry in found
            .iter()
            .filter_map(|p| p.read_dir().ok())
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            // `*` does not stand for hidden names.
            if (part.starts_with('.') || !name.starts_with('.')) && glob_match(part, &name) {
                next.push(entry.path());
            }
            if next.len() >= MAX_MATCHES {
                break;
            }
        }
        next.sort();
        found = next;
    }
    found
}

struct Size {
    bytes: u64,
    /// False when the time ran out first.
    is_all: bool,
}

impl Default for Size {
    fn default() -> Self {
        Self {
            bytes: 0,
            is_all: true,
        }
    }
}

impl std::fmt::Display for Size {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.is_all {
            f.write_str("more than ")?;
        }
        let mut size = self.bytes as f64;
        let mut unit = "bytes";
        for next in ["KB", "MB", "GB", "TB"] {
            if size < 1024.0 {
                break;
            }
            size /= 1024.0;
            unit = next;
        }
        let digits = usize::from(unit != "bytes" && size < 10.0);
        write!(f, "{size:.digits$} {unit}")
    }
}

/// What `path` takes on the disk, or `None` when it is not there. Links are not followed,
/// because deleting a link leaves its target alone.
fn measure(path: &Path, until: Instant) -> Option<Size> {
    let top = path.symlink_metadata().ok()?;
    let mut size = Size {
        bytes: on_disk(&top),
        is_all: true,
    };
    let mut open = if top.is_dir() {
        vec![path.to_path_buf()]
    } else {
        Vec::new()
    };
    while let Some(folder) = open.pop() {
        for entry in folder.read_dir().into_iter().flatten().flatten() {
            if Instant::now() > until {
                size.is_all = false;
                return Some(size);
            }
            if let Ok(meta) = entry.metadata() {
                size.bytes += on_disk(&meta);
                if meta.is_dir() {
                    open.push(entry.path());
                }
            }
        }
    }
    Some(size)
}

#[cfg(unix)]
fn on_disk(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(meta) * 512
}

#[cfg(not(unix))]
fn on_disk(meta: &std::fs::Metadata) -> u64 {
    meta.len()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::folder_deletes::folder_deletes;

    fn card(command: &str) -> DeleteCard {
        describe(&folder_deletes(command, Some("/srv"), "/"))
    }

    #[test]
    fn the_question_names_the_folders_and_their_sizes() {
        // Not below /tmp, where folders are scratch.
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let at = root.path().to_string_lossy().into_owned();
        for name in ["a", "b", ".hidden"] {
            let target = root.path().join(name).join("target");
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join("lib"), vec![1u8; 3 << 20]).unwrap();
        }
        std::fs::create_dir(root.path().join("c")).unwrap();
        std::os::unix::fs::symlink("/usr", root.path().join("link")).unwrap();

        let all = card(&format!("cd {at} && rm -rf */target"));
        assert_eq!(all.title, "Delete 2 folders, 6.0 MB?");
        assert_eq!(all.items[0].name, short(&format!("{at}/a/target")));
        assert_eq!(all.items[0].detail, "3.0 MB");

        let text = card(&format!("rm -r {at}/a {at}/gone")).text("rm -r a gone");
        assert!(
            text.starts_with("Delete this folder, 3.0 MB?\n- "),
            "{text}"
        );
        assert!(text.contains("/a (3.0 MB)\n- "), "{text}");
        assert!(
            text.contains("/gone (not there now)\n\nCommand: rm -r a gone"),
            "{text}"
        );

        let link = card(&format!("rm -r {at}/link"));
        assert_eq!(link.items[0].detail, "only a link");
        let none = card(&format!("rm -r {at}/x*"));
        assert_eq!(none.items[0].detail, "nothing there now");
    }

    #[test]
    fn what_only_the_command_knows_is_said_so() {
        let remote = card("ssh -p 22 me@mac-mini 'rm -rf ~/models/x'");
        assert_eq!(remote.title, "Delete this folder?");
        assert_eq!(remote.items[0].name, "mac-mini: ~/models/x");
        let search = card("find /srv/work -name target -exec rm -r {} +");
        assert_eq!(search.items[0].name, "/srv/work");
        assert_eq!(search.title, "Delete these folders?");
        assert_eq!(
            search.items[0].detail,
            "only what is called \"target\" in there"
        );
        let list = card("ls /srv | xargs rm -r");
        assert_eq!(list.items[0].name, "Folders from a list");
        let unclear = card("rm -rf \"$APP/\"*");
        assert_eq!(unclear.items[0].name, "$APP/*");
        let braces = card("rm -rf /srv/{none,gone}/x");
        assert_eq!(braces.items[1].name, "/srv/gone/x");
    }

    #[test]
    fn a_long_list_is_cut() {
        let names: Vec<String> = (0..40).map(|n| format!("/srv/none-{n}")).collect();
        let card = card(&format!("rm -r {}", names.join(" ")));
        assert_eq!(card.title, "Delete 40 folders?");
        assert_eq!(card.items.len(), MAX_SHOWN);
        assert_eq!(card.items[MAX_SHOWN - 1].name, "and 29 more");
    }

    #[test]
    fn measuring_stops_when_the_time_is_up() {
        let size = measure(Path::new("/usr"), Instant::now()).unwrap();
        assert!(!size.is_all);
        assert!(size.to_string().starts_with("more than "));
        assert!(measure(Path::new("/none/there"), Instant::now()).is_none());
    }
}
