//! Tells a person that a newer Modesty is out, and how it gets onto their computer.
//!
//! The app asks its own server, and the server asks GitHub at most once a day. Nothing is
//! downloaded or installed here. A computer that gets its versions from somewhere else, such as a
//! company's own update feed, never asks GitHub.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::config::ModestyConfig;
use crate::github_update::{check_github_release, GithubReleaseCheck};
use crate::updates::{is_newer_version, load_manifest};

/// How long an answer from GitHub counts.
const ASK_EVERY_SECS: u64 = 24 * 60 * 60;
/// The shortest time between two questions when somebody presses the button again and again.
const ASK_AGAIN_SECS: u64 = 30;
const DPKG_INFO_DIR: &str = "/var/lib/dpkg/info";

/// How a copy of Modesty came onto the computer. A new version has to come the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    MacApp,
    WindowsPackage,
    DebianPackage,
    /// Plain files that `modesty update` replaces.
    Files,
}

impl InstallKind {
    pub(crate) fn of(program: &Path) -> Self {
        Self::of_with(program, Path::new(DPKG_INFO_DIR))
    }

    fn of_with(program: &Path, dpkg_info: &Path) -> Self {
        // Linux says this about a program whose file was replaced while it runs.
        let path = program.to_string_lossy();
        let path = path.strip_suffix(" (deleted)").unwrap_or(&path);
        let lower = path.replace('\\', "/").to_lowercase();
        if lower.contains(".app/contents/macos/") {
            Self::MacApp
        } else if lower.contains("/windowsapps/") {
            Self::WindowsPackage
        } else if std::fs::read_to_string(dpkg_info.join("modesty-desktop.list"))
            .is_ok_and(|files| files.lines().any(|file| file == path))
        {
            Self::DebianPackage
        } else {
            Self::Files
        }
    }

    /// The kind of the copy at `program`, or of the running one.
    pub fn at(program: Option<&Path>) -> Self {
        match program {
            Some(program) => Self::of(program),
            None => std::env::current_exe().map_or(Self::Files, |exe| Self::of(&exe)),
        }
    }

    /// What to say when the files of this copy must not be replaced one by one.
    ///
    /// A signed Mac app stops matching its signature when one file in it changes, Windows lets
    /// nobody write into an installed MSIX package, and the files of a Debian package belong to
    /// the package manager.
    pub fn refusal(self, check: &GithubReleaseCheck) -> Option<String> {
        let (tag, page) = (&check.tag_name, &check.html_url);
        let whole = |kind: &str| {
            format!(
                "This copy of Modesty is part of {kind}, which only works in one piece. \
                 Download {tag} and install it over this one: {page}"
            )
        };
        match self {
            Self::Files => None,
            Self::MacApp => Some(whole("a Mac app")),
            Self::WindowsPackage => Some(whole("a Windows app package")),
            Self::DebianPackage => Some(match NewVersion::of(check, self) {
                Some(new) => format!(
                    "This copy of Modesty was installed as a package, so the new version is a \
                     package too. Download {} and then run: {}",
                    new.download_url.unwrap_or_default(),
                    new.command.unwrap_or_default()
                ),
                None => format!(
                    "This copy of Modesty was installed as a package, and {tag} has no package \
                     for this computer: {page}"
                ),
            }),
        }
    }
}

/// A newer version with a file for this computer, and the steps to install it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewVersion {
    pub version: String,
    pub how: InstallKind,
    /// The file to download, unless `modesty update` does that.
    pub download_url: Option<String>,
    /// What to type into a terminal, if anything.
    pub command: Option<String>,
    pub page_url: String,
}

impl NewVersion {
    /// The steps for `check`, or `None` when the release has nothing for this computer.
    fn of(check: &GithubReleaseCheck, how: InstallKind) -> Option<Self> {
        let file = |ending: &str, arch: &[&str]| {
            let named = |name: &&String| {
                name.ends_with(ending) && arch.iter().any(|arch| name.contains(arch))
            };
            check.available_assets.iter().find(named).cloned()
        };
        let arch: &[&str] = match check.target_arch.as_str() {
            "aarch64" => &["arm64", "aarch64"],
            "x86_64" => &["x86_64", "amd64"],
            _ => &[],
        };
        let (file, command) = match how {
            InstallKind::MacApp => (Some(file(".dmg", arch)?), None),
            InstallKind::DebianPackage => {
                let file = file(".deb", arch)?;
                let command = format!("sudo apt install ./{file}");
                (Some(file), Some(command))
            }
            InstallKind::Files => {
                check.asset.as_ref()?;
                (None, Some("modesty update".to_string()))
            }
            // There is no public Windows package yet.
            InstallKind::WindowsPackage => return None,
        };
        Some(Self {
            version: check.latest_version.clone(),
            how,
            download_url: file.map(|file| {
                format!(
                    "https://github.com/{}/releases/download/{}/{file}",
                    check.repo, check.tag_name
                )
            }),
            command,
            page_url: check.html_url.clone(),
        })
    }
}

/// The answer to the app.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UpdateNotice {
    /// The user's own switch.
    pub enabled: bool,
    /// Versions for this computer come from somewhere else, so GitHub is never asked.
    pub managed: bool,
    pub current_version: String,
    /// Seconds since 1970 of the last answer from GitHub.
    pub checked_at: Option<u64>,
    pub new_version: Option<NewVersion>,
    pub error: Option<String>,
}

/// The last answer from GitHub, kept so that every start of the app does not ask again.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LastAnswer {
    checked_at: u64,
    check: GithubReleaseCheck,
}

fn answer_file(cfg: &ModestyConfig) -> PathBuf {
    cfg.resolved_updates_dir().join("latest-release.json")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Look for a newer version. `asked_by_hand` asks GitHub even if the last answer is fresh or the
/// switch is off, because somebody pressed the button.
pub async fn look_for_new_version(cfg: &ModestyConfig, asked_by_hand: bool) -> UpdateNotice {
    let how = InstallKind::at(None);
    look(cfg, env!("CARGO_PKG_VERSION"), how, asked_by_hand, None).await
}

async fn look(
    cfg: &ModestyConfig,
    current: &str,
    how: InstallKind,
    asked_by_hand: bool,
    api_base: Option<&str>,
) -> UpdateNotice {
    // Two windows that open together ask once.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::const_new(());
    let mut notice = UpdateNotice {
        enabled: cfg.look_for_updates,
        managed: cfg.firm_config_active
            || cfg.resolved_updates_feed_url().is_some()
            || load_manifest(&cfg.resolved_updates_dir()).is_ok_and(|m| !m.releases.is_empty()),
        current_version: current.to_string(),
        ..UpdateNotice::default()
    };
    if notice.managed || !(notice.enabled || asked_by_hand) {
        return notice;
    }
    let _guard = ONE_AT_A_TIME.lock().await;
    let repo = cfg.resolved_github_repo();
    let path = answer_file(cfg);
    let mut last = std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<LastAnswer>(&raw).ok())
        .filter(|last| last.check.repo.eq_ignore_ascii_case(&repo));
    let keep = if asked_by_hand {
        ASK_AGAIN_SECS
    } else {
        ASK_EVERY_SECS
    };
    let fresh = last
        .as_ref()
        .and_then(|last| unix_now().checked_sub(last.checked_at))
        .is_some_and(|age| age < keep);
    if !fresh {
        // No key is sent along: a public question needs none.
        match check_github_release(&repo, current, None, api_base).await {
            Ok(check) => {
                let answer = LastAnswer {
                    checked_at: unix_now(),
                    check,
                };
                if let Err(err) = keep_answer(&path, &answer) {
                    tracing::warn!("could not keep the answer about new versions: {err:#}");
                }
                last = Some(answer);
            }
            Err(err) => notice.error = Some(format!("{err:#}")),
        }
    }
    if let Some(last) = last {
        notice.checked_at = Some(last.checked_at);
        // The kept answer can be older than this program.
        if is_newer_version(current, None, &last.check.latest_version, None)
            && !last.check.prerelease
        {
            notice.new_version = NewVersion::of(&last.check, how);
        }
    }
    notice
}

fn keep_answer(path: &Path, answer: &LastAnswer) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    modesty_secrets::write_atomic_private(path, &serde_json::to_vec(answer)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github_update::serve_releases;
    use serde_json::json;

    fn release(tag: &str) -> serde_json::Value {
        let version = tag.trim_start_matches('v');
        let file = |name: String| json!({ "name": name, "browser_download_url": format!("https://x/{name}"), "size": 1 });
        json!({
            "tag_name": tag, "draft": false, "prerelease": false,
            "html_url": format!("https://github.com/o/r/releases/tag/{tag}"),
            "assets": [
                file(format!("Modesty-{version}-macos-arm64.dmg")),
                file(format!("Modesty-{version}-linux-x86_64.deb")),
                file(format!("Modesty-{version}-linux-x86_64.tar.gz")),
                file("modesty-Linux-X64".into()),
                file("modesty-macOS-ARM64".into()),
            ]
        })
    }

    async fn check(os: &str, arch: &str, tag: &str) -> GithubReleaseCheck {
        let base = serve_releases(json!([release(tag)])).await;
        crate::github_update::check_github_release_for_target(
            "o/r",
            "1.0.1",
            os,
            arch,
            None,
            Some(&base),
        )
        .await
        .unwrap()
    }

    fn config(dir: &tempfile::TempDir) -> ModestyConfig {
        ModestyConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            updates_dir: Some(dir.path().join("updates").to_string_lossy().into_owned()),
            github_repo: Some("o/r".into()),
            ..ModestyConfig::default()
        }
    }

    #[test]
    fn a_copy_knows_how_it_was_installed() {
        let dpkg = tempfile::tempdir().unwrap();
        std::fs::write(
            dpkg.path().join("modesty-desktop.list"),
            "/.\n/usr\n/usr/bin\n/usr/bin/modesty\n/usr/bin/modesty-desktop\n",
        )
        .unwrap();
        for (path, kind) in [
            (
                "/Applications/Modesty.app/Contents/MacOS/modesty",
                InstallKind::MacApp,
            ),
            (
                r"C:\Program Files\WindowsApps\Onyx.Modesty_1.0.0.0_x64__abc\modesty.exe",
                InstallKind::WindowsPackage,
            ),
            ("/usr/bin/modesty", InstallKind::DebianPackage),
            ("/usr/bin/modesty (deleted)", InstallKind::DebianPackage),
            ("/usr/bin/modest", InstallKind::Files),
            ("/home/me/.local/bin/modesty", InstallKind::Files),
            (r"C:\Users\me\Modesty\modesty.exe", InstallKind::Files),
            ("/Users/me/my.apps/modesty", InstallKind::Files),
        ] {
            let found = InstallKind::of_with(Path::new(path), dpkg.path());
            assert_eq!(found, kind, "{path}");
        }
        let none = dpkg.path().join("none");
        let found = InstallKind::of_with(Path::new("/usr/bin/modesty"), &none);
        assert_eq!(found, InstallKind::Files);
    }

    #[tokio::test]
    async fn every_kind_of_copy_gets_its_own_steps() {
        let linux = check("linux", "x86_64", "v1.0.2").await;
        let new = NewVersion::of(&linux, InstallKind::DebianPackage).unwrap();
        assert_eq!(new.version, "1.0.2");
        assert_eq!(
            new.download_url.as_deref(),
            Some("https://github.com/o/r/releases/download/v1.0.2/Modesty-1.0.2-linux-x86_64.deb")
        );
        assert_eq!(
            new.command.as_deref(),
            Some("sudo apt install ./Modesty-1.0.2-linux-x86_64.deb")
        );
        let new = NewVersion::of(&linux, InstallKind::Files).unwrap();
        assert_eq!(new.download_url, None);
        assert_eq!(new.command.as_deref(), Some("modesty update"));

        let mac = check("macos", "aarch64", "v1.0.2").await;
        let new = NewVersion::of(&mac, InstallKind::MacApp).unwrap();
        assert!(new.download_url.unwrap().ends_with("-macos-arm64.dmg"));
        assert_eq!(new.command, None);

        // Nothing is announced that this computer cannot install.
        for (os, arch, how) in [
            ("macos", "x86_64", InstallKind::MacApp),
            ("linux", "aarch64", InstallKind::DebianPackage),
            ("linux", "aarch64", InstallKind::Files),
            ("windows", "x86_64", InstallKind::Files),
            ("windows", "x86_64", InstallKind::WindowsPackage),
        ] {
            let check = check(os, arch, "v1.0.2").await;
            assert_eq!(NewVersion::of(&check, how), None, "{os} {arch}");
        }
    }

    #[tokio::test]
    async fn a_package_says_which_file_to_install() {
        let check = check("linux", "x86_64", "v1.0.2").await;
        let text = InstallKind::DebianPackage.refusal(&check).unwrap();
        assert!(text.contains("/v1.0.2/Modesty-1.0.2-linux-x86_64.deb"));
        assert!(text.ends_with("sudo apt install ./Modesty-1.0.2-linux-x86_64.deb"));
        assert!(InstallKind::MacApp.refusal(&check).is_some());
        assert_eq!(InstallKind::Files.refusal(&check), None);
    }

    #[tokio::test]
    async fn github_is_asked_once_a_day_and_the_answer_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        let base = serve_releases(json!([release("v1.0.2")])).await;
        let deb = InstallKind::DebianPackage;
        let first = look(&cfg, "1.0.1", deb, false, Some(&base)).await;
        assert_eq!(first.new_version.as_ref().unwrap().version, "1.0.2");
        assert_eq!(first.error, None);

        // The next start does not ask: this address answers nobody.
        let nobody = Some("http://127.0.0.1:9");
        let second = look(&cfg, "1.0.1", deb, false, nobody).await;
        assert_eq!(second.new_version, first.new_version);
        assert_eq!(second.checked_at, first.checked_at);
        assert_eq!(second.error, None);

        // After the update the kept answer is no news any more.
        let updated = look(&cfg, "1.0.2", deb, false, nobody).await;
        assert_eq!(updated.new_version, None);
        assert_eq!(updated.error, None);

        // An old answer is asked again, and stays when GitHub does not answer.
        let path = answer_file(&cfg);
        let mut old: LastAnswer = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        old.checked_at -= ASK_EVERY_SECS + 1;
        keep_answer(&path, &old).unwrap();
        let offline = look(&cfg, "1.0.1", deb, false, nobody).await;
        assert!(offline.error.is_some());
        assert_eq!(offline.new_version, first.new_version);
        let newer = serve_releases(json!([release("v1.1.0")])).await;
        let again = look(&cfg, "1.0.1", deb, false, Some(&newer)).await;
        assert_eq!(again.new_version.unwrap().version, "1.1.0");
    }

    #[tokio::test]
    async fn the_switch_and_other_sources_keep_modesty_from_asking() {
        let dir = tempfile::tempdir().unwrap();
        let base = serve_releases(json!([release("v1.0.2")])).await;
        let mut cfg = config(&dir);
        cfg.look_for_updates = false;
        let off = look(&cfg, "1.0.1", InstallKind::Files, false, Some(&base)).await;
        assert_eq!((off.enabled, off.checked_at), (false, None));
        assert_eq!(off.new_version, None);
        let by_hand = look(&cfg, "1.0.1", InstallKind::Files, true, Some(&base)).await;
        assert!(by_hand.checked_at.is_some());

        for managed in ["feed", "firm"] {
            let dir = tempfile::tempdir().unwrap();
            let mut cfg = config(&dir);
            match managed {
                "feed" => cfg.updates_feed_url = Some("https://updates.example".into()),
                _ => cfg.firm_config_active = true,
            }
            for by_hand in [false, true] {
                let notice = look(&cfg, "1.0.1", InstallKind::Files, by_hand, Some(&base)).await;
                assert!(notice.managed, "{managed}");
                assert_eq!((notice.checked_at, notice.new_version), (None, None));
            }
        }
    }
}
