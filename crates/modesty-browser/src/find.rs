//! Which browser on this computer can be used.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundBrowser {
    /// The name people know, for example "Microsoft Edge".
    pub name: &'static str,
    pub path: PathBuf,
}

/// Set to the path of a Chromium browser to use that one.
const OVERRIDE: &str = "MODESTY_BROWSER";

pub fn find_browser() -> Option<FoundBrowser> {
    if let Some(path) = std::env::var_os(OVERRIDE).map(PathBuf::from) {
        return path.is_file().then_some(FoundBrowser {
            name: "Your browser",
            path,
        });
    }
    first_there(candidates(), Path::is_file)
}

fn first_there(
    list: Vec<(&'static str, PathBuf)>,
    is_there: impl Fn(&Path) -> bool,
) -> Option<FoundBrowser> {
    list.into_iter()
        .find(|(_, path)| is_there(path))
        .map(|(name, path)| FoundBrowser { name, path })
}

/// Every Windows PC has Edge, so it comes first there. Elsewhere Chrome is the common one.
#[cfg(windows)]
fn candidates() -> Vec<(&'static str, PathBuf)> {
    let roots: Vec<PathBuf> = [
        "ProgramFiles(x86)",
        "ProgramFiles",
        "ProgramW6432",
        "LOCALAPPDATA",
    ]
    .iter()
    .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
    // A plugin gets only a few variables, so the usual places are named as well.
    .chain([
        PathBuf::from(r"C:\Program Files (x86)"),
        PathBuf::from(r"C:\Program Files"),
    ])
    .collect();
    [
        ("Microsoft Edge", r"Microsoft\Edge\Application\msedge.exe"),
        ("Google Chrome", r"Google\Chrome\Application\chrome.exe"),
        (
            "Brave",
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
        ),
    ]
    .iter()
    .flat_map(|(name, rest)| roots.iter().map(move |root| (*name, root.join(rest))))
    .collect()
}

#[cfg(target_os = "macos")]
fn candidates() -> Vec<(&'static str, PathBuf)> {
    let roots: Vec<PathBuf> = std::iter::once(PathBuf::from("/Applications"))
        .chain(dirs::home_dir().map(|h| h.join("Applications")))
        .collect();
    [
        ("Google Chrome", "Google Chrome"),
        ("Microsoft Edge", "Microsoft Edge"),
        ("Brave", "Brave Browser"),
        ("Chromium", "Chromium"),
    ]
    .iter()
    .flat_map(|(name, app)| {
        roots
            .iter()
            .map(move |root| (*name, root.join(format!("{app}.app/Contents/MacOS/{app}"))))
    })
    .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn candidates() -> Vec<(&'static str, PathBuf)> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    [
        ("Google Chrome", "google-chrome-stable"),
        ("Google Chrome", "google-chrome"),
        ("Chromium", "chromium"),
        ("Chromium", "chromium-browser"),
        ("Microsoft Edge", "microsoft-edge-stable"),
        ("Microsoft Edge", "microsoft-edge"),
        ("Brave", "brave-browser"),
        ("Brave", "brave"),
    ]
    .iter()
    .flat_map(|(name, exe)| dirs.iter().map(move |dir| (*name, dir.join(exe))))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_browser_that_is_there_is_taken() {
        let list = || {
            vec![
                ("Microsoft Edge", PathBuf::from("/a/edge")),
                ("Google Chrome", PathBuf::from("/a/chrome")),
            ]
        };
        let found = first_there(list(), |p| p.ends_with("chrome")).unwrap();
        assert_eq!(found.name, "Google Chrome");
        assert_eq!(
            first_there(list(), |_| true).unwrap().name,
            "Microsoft Edge"
        );
        assert_eq!(first_there(list(), |_| false), None);
    }

    #[test]
    fn this_system_has_places_to_look() {
        assert!(!candidates().is_empty());
    }
}
