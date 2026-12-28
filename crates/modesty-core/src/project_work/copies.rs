//! A copy of the code for every step that changes it.
//!
//! A step works on its own branch in its own git worktree beside the owner's folder. Finished
//! steps are collected on one branch of the project. The owner's folder, and the branch they are
//! on, stay as they are until the owner takes the result over with [`take_over`].

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use anyhow::{anyhow, Context, Result};

/// Most of a diff that the one who checks a step gets to read.
const MAX_DIFF_CHARS: usize = 24_000;
/// What tools leave behind by themselves. It is no work of a helper, also where the repository does
/// not say so.
const LEFT_BY_TOOLS: &str = "\n__pycache__/\n*.pyc\n.pytest_cache/\n.mypy_cache/\n.ruff_cache/\n\
                             .coverage\nnode_modules/\n.venv/\n.DS_Store\nThumbs.db\n";

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    git_with(dir, None, args)
}

fn git_with(dir: &Path, setting: Option<&str>, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(["-c", "user.name=Modesty", "-c", "user.email=modesty@local"])
        .args(setting.iter().flat_map(|s| ["-c", *s]))
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("git did not start")?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = match said.trim() {
            "" => String::from_utf8_lossy(&out.stdout).trim().to_string(),
            text => text.to_string(),
        };
        return Err(anyhow!("git {}: {said}", args.first().unwrap_or(&"")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Held by whoever makes, lists or removes copies. Git reads the list of all copies for that, and
/// stops when it finds one that is only half there.
fn alone() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// The repository a folder is in. `None` when it is in none, or in one without a commit.
pub(crate) fn repo_of(folder: &Path) -> Option<PathBuf> {
    git(folder, &["rev-parse", "--verify", "HEAD"]).ok()?;
    git(folder, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(PathBuf::from)
}

/// Whether the owner has changes that are not committed, and so are in no copy.
pub(crate) fn has_open_changes(folder: &Path) -> bool {
    git(folder, &["status", "--porcelain"]).is_ok_and(|s| !s.is_empty())
}

/// A name for branches and folders made of the project's title.
pub(crate) fn slug(title: &str, id: &str) -> String {
    let words: String = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let words: Vec<&str> = words.split('-').filter(|w| !w.is_empty()).take(4).collect();
    let id: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(6)
        .collect();
    match words.is_empty() {
        true => id,
        false => format!("{}-{id}", words.join("-")),
    }
}

fn tip_of(repo: &Path, branch: &str) -> Option<String> {
    let full = format!("refs/heads/{branch}");
    git(repo, &["rev-parse", "--verify", "--quiet", &full]).ok()
}

fn is_in(repo: &Path, commit: &str, later: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", commit, later]).is_ok()
}

/// Moving a branch that somebody has open would make their folder look changed.
fn must_not_be_open(repo: &Path, branch: &str) -> Result<()> {
    let open = format!("branch refs/heads/{branch}");
    let _alone = alone();
    match git(repo, &["worktree", "list", "--porcelain"])?
        .lines()
        .any(|l| l == open)
    {
        true => Err(anyhow!(
            "The branch {branch} is open in your folder. Switch back to your own branch, then try again."
        )),
        false => Ok(()),
    }
}

/// Makes the branch of the project, from where the owner is now. If it is there and the owner has
/// everything on it, it moves up to where they are.
pub(crate) fn start_branch(repo: &Path, branch: &str) -> Result<()> {
    must_not_be_open(repo, branch)?;
    match tip_of(repo, branch) {
        None => {
            let _alone = alone();
            git(repo, &["branch", branch, "HEAD"])?;
        }
        Some(tip) if is_in(repo, &tip, "HEAD") => {
            let full = format!("refs/heads/{branch}");
            git(repo, &["update-ref", &full, "HEAD", &tip])?;
        }
        Some(_) => {}
    }
    Ok(())
}

/// Whether the project's branch holds something that is not in the owner's folder yet.
pub(crate) fn can_take_over(folder: &Path, branch: &str) -> bool {
    tip_of(folder, branch).is_some_and(|tip| !is_in(folder, &tip, "HEAD"))
}

/// What a step changed.
#[derive(Debug)]
pub(crate) struct Changes {
    pub files: Vec<String>,
    /// Those of them that were not there before.
    pub new: Vec<String>,
    pub text: String,
}

/// The copy of one step.
#[derive(Debug, Clone)]
pub(crate) struct Copy {
    pub repo: PathBuf,
    /// The top of the copy.
    pub dir: PathBuf,
    /// The folder of the project inside the copy.
    pub folder: PathBuf,
    pub branch: String,
    /// The branch of the project.
    pub into: String,
}

impl Copy {
    /// Where the copy of a step belongs, whether it is there or not.
    pub(crate) fn of_step(repo: &Path, folder: &Path, into: &str, pos: u32) -> Result<Self> {
        let name = repo.file_name().and_then(|n| n.to_str()).unwrap_or("code");
        let last = into.rsplit('/').next().unwrap_or(into);
        let dir = repo
            .parent()
            .ok_or_else(|| anyhow!("the folder has no place beside it"))?
            .join(format!("{name}-modesty"))
            .join(format!("{last}-{pos}"));
        let repo_real = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        let folder_real = folder
            .canonicalize()
            .unwrap_or_else(|_| folder.to_path_buf());
        let inside = folder_real
            .strip_prefix(&repo_real)
            .unwrap_or(Path::new(""));
        Ok(Self {
            repo: repo.to_path_buf(),
            folder: dir.join(inside),
            dir,
            branch: format!("{into}-{pos}"),
            into: into.to_string(),
        })
    }

    pub(crate) fn make(&self) -> Result<()> {
        if self.dir.join(".git").exists() {
            return Ok(());
        }
        let _alone = alone();
        std::fs::create_dir_all(self.dir.parent().unwrap_or(&self.dir))?;
        // Forgets copies whose folder somebody deleted by hand.
        git(&self.repo, &["worktree", "prune"])?;
        let dir = self.dir.to_string_lossy();
        if tip_of(&self.repo, &self.branch).is_some() {
            git(&self.repo, &["worktree", "add", &dir, &self.branch])?;
        } else {
            git(
                &self.repo,
                &["worktree", "add", "-b", &self.branch, &dir, &self.into],
            )?;
        }
        Ok(())
    }

    /// The setting that keeps [`LEFT_BY_TOOLS`] out, on top of what the owner ignores everywhere. The
    /// list is with what git knows about this copy, so it goes away together with it.
    fn ignoring(&self) -> Result<String> {
        let known = git(&self.dir, &["rev-parse", "--absolute-git-dir"])?;
        let list = Path::new(&known).join("modesty-ignore");
        if !list.exists() {
            let set = git(&self.dir, &["config", "--path", "core.excludesFile"]).ok();
            let usual = || {
                let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
                let config = config.or_else(|| Some(dirs::home_dir()?.join(".config")))?;
                Some(config.join("git/ignore"))
            };
            let owners = set.map(PathBuf::from).or_else(usual);
            let owners = owners.and_then(|at| std::fs::read_to_string(at).ok());
            std::fs::write(&list, owners.unwrap_or_default() + LEFT_BY_TOOLS)?;
        }
        Ok(format!("core.excludesFile={}", list.display()))
    }

    /// Commits what the helper changed, and brings in what other steps finished meanwhile.
    /// `false` when both changed the same lines. Then the copy is as it was before.
    pub(crate) fn join(&self, title: &str) -> Result<bool> {
        if git(
            &self.dir,
            &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
        )
        .is_ok()
            && !git(&self.dir, &["ls-files", "--unmerged"])?.is_empty()
        {
            git(&self.dir, &["merge", "--abort"])?;
            return Ok(false);
        }
        let ignoring = self.ignoring()?;
        let here = |args: &[&str]| git_with(&self.dir, Some(&ignoring), args);
        let changed = !here(&["status", "--porcelain"])?.is_empty();
        let merging = git(
            &self.dir,
            &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
        )
        .is_ok();
        if changed || merging {
            here(&["add", "-A"])?;
            git(&self.dir, &["commit", "-m", title])?;
        }
        if git(&self.dir, &["merge", "--no-edit", &self.into]).is_err() {
            git(&self.dir, &["merge", "--abort"])?;
            return Ok(false);
        }
        Ok(true)
    }

    pub(crate) fn changes(&self) -> Result<Changes> {
        let range = format!("{}...HEAD", self.into);
        let names = |more: &[&str]| -> Result<Vec<String>> {
            let args = [&["diff", "--name-only"], more, &[range.as_str()]].concat();
            Ok(git(&self.dir, &args)?.lines().map(str::to_string).collect())
        };
        let diff = git(&self.dir, &["diff", "--stat", "--patch", &range])?;
        let text = match diff.char_indices().nth(MAX_DIFF_CHARS) {
            Some((end, _)) => format!("{}\n[the rest is left out]", &diff[..end]),
            None => diff,
        };
        Ok(Changes {
            files: names(&[])?,
            new: names(&["--diff-filter=A"])?,
            text,
        })
    }

    /// Puts the step on the project's branch. `false` when another step was faster, so that what
    /// was checked is not what would be there.
    pub(crate) fn hand_in(&self) -> Result<bool> {
        must_not_be_open(&self.repo, &self.into)?;
        let full = format!("refs/heads/{}", self.into);
        let before = git(&self.repo, &["rev-parse", &full])?;
        let mine = git(&self.dir, &["rev-parse", "HEAD"])?;
        if !is_in(&self.dir, &before, &mine) {
            return Ok(false);
        }
        // Moves the branch only if it is still where it was.
        Ok(git(&self.repo, &["update-ref", &full, &mine, &before]).is_ok())
    }

    /// Takes the copy away once its work is on the project's branch. Git refuses when there is
    /// something in it that is not committed.
    pub(crate) fn remove(&self) -> Result<()> {
        let mine = git(&self.dir, &["rev-parse", "HEAD"])?;
        git(
            &self.repo,
            &["merge-base", "--is-ancestor", &mine, &self.into],
        )?;
        let ignoring = self.ignoring()?;
        let _alone = alone();
        git_with(
            &self.repo,
            Some(&ignoring),
            &["worktree", "remove", &self.dir.to_string_lossy()],
        )?;
        git(&self.repo, &["branch", "-D", &self.branch])?;
        self.tidy();
        Ok(())
    }

    fn tidy(&self) {
        if let Some(parent) = self.dir.parent() {
            // Goes only when it is empty.
            let _ = std::fs::remove_dir(parent);
        }
    }

    /// Takes away the copy of a step that is not in the plan any more. What the helper did stays
    /// on its branch.
    pub(crate) fn put_away(&self) -> Result<()> {
        if !self.dir.join(".git").exists() {
            return Ok(());
        }
        let ignoring = self.ignoring()?;
        let here = |args: &[&str]| git_with(&self.dir, Some(&ignoring), args);
        if !here(&["status", "--porcelain"])?.is_empty() {
            here(&["add", "-A"])?;
            let message = "Unfinished, the plan changed";
            git(&self.dir, &["commit", "--no-verify", "-m", message])?;
        }
        let dir = self.dir.to_string_lossy();
        let _alone = alone();
        git_with(&self.repo, Some(&ignoring), &["worktree", "remove", &dir])?;
        self.tidy();
        Ok(())
    }
}

/// Brings the project's branch into the folder of the owner. Says in plain words why not.
pub(crate) fn take_over(folder: &Path, branch: &str, title: &str) -> Result<()> {
    if !git(folder, &["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        return Err(anyhow!(
            "Your folder has changes that are not committed. Commit them first, then try again."
        ));
    }
    let message = format!("{title} (by Modesty)");
    if let Err(e) = git(folder, &["merge", "--no-ff", "-m", &message, branch]) {
        // Without a merge under way there is nothing to undo.
        let _ = git(folder, &["merge", "--abort"]);
        return Err(anyhow!(
            "The changes do not fit what is in your folder now, so nothing was changed. They are on the branch {branch}. ({e})"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("shop");
        std::fs::create_dir_all(repo.join("app")).unwrap();
        git(&repo, &["init", "-b", "main"]).unwrap();
        // Git for Windows would change the ends of the lines.
        git(&repo, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(repo.join("app/a.txt"), "one\n").unwrap();
        assert_eq!(repo_of(&repo), None, "nothing to copy yet");
        git(&repo, &["add", "-A"]).unwrap();
        git(&repo, &["commit", "-m", "start"]).unwrap();
        (dir, repo)
    }
    fn copy(repo: &Path, pos: u32) -> Copy {
        start_branch(repo, "modesty/shop-1").unwrap();
        let copy = Copy::of_step(repo, &repo.join("app"), "modesty/shop-1", pos).unwrap();
        copy.make().unwrap();
        copy
    }

    #[test]
    fn two_steps_work_side_by_side_and_the_owner_takes_it_over() {
        let (_dir, repo) = repo();
        let (a, b) = (copy(&repo, 1), copy(&repo, 2));
        assert!(a.folder.ends_with("shop-modesty/shop-1-1/app"));
        std::fs::write(a.folder.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(b.folder.join("b.txt"), "new\n").unwrap();
        assert!(a.join("first").unwrap() && b.join("second").unwrap());
        assert_eq!(a.changes().unwrap().new, Vec::<String>::new());
        assert_eq!(b.changes().unwrap().new, ["app/b.txt"]);
        assert!(a.hand_in().unwrap());
        assert!(
            !b.hand_in().unwrap(),
            "it was checked without the first one"
        );
        assert!(b.join("second").unwrap() && b.hand_in().unwrap());
        assert_eq!(b.changes().unwrap().files, Vec::<String>::new());
        a.remove().unwrap();
        b.remove().unwrap();
        assert!(!repo.parent().unwrap().join("shop-modesty").exists());

        assert_eq!(
            std::fs::read_to_string(repo.join("app/a.txt")).unwrap(),
            "one\n"
        );
        take_over(&repo.join("app"), "modesty/shop-1", "Shop").unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("app/a.txt")).unwrap(),
            "one\ntwo\n"
        );
        assert!(repo.join("app/b.txt").exists());
    }

    #[test]
    fn what_tools_leave_behind_is_no_part_of_the_work() {
        let (_dir, repo) = repo();
        let copy = copy(&repo, 1);
        std::fs::create_dir_all(copy.folder.join("__pycache__")).unwrap();
        std::fs::write(copy.folder.join("__pycache__/a.cpython-314.pyc"), "x").unwrap();
        std::fs::write(copy.folder.join("b.txt"), "new\n").unwrap();
        assert!(copy.join("first").unwrap());
        assert_eq!(copy.changes().unwrap().files, ["app/b.txt"]);
        // With nothing but that there is nothing to commit, and the copy can go.
        assert!(copy.join("first").unwrap() && copy.hand_in().unwrap());
        copy.remove().unwrap();
        assert!(!copy.dir.exists());
        assert!(git(&repo, &["status", "--porcelain"]).unwrap().is_empty());
    }

    #[test]
    fn copies_can_be_made_and_removed_at_the_same_moment() {
        let (_dir, repo) = repo();
        start_branch(&repo, "modesty/shop-1").unwrap();
        std::thread::scope(|s| {
            for pos in 1..=8 {
                let repo = &repo;
                s.spawn(move || {
                    for _ in 0..3 {
                        let copy =
                            Copy::of_step(repo, &repo.join("app"), "modesty/shop-1", pos).unwrap();
                        copy.make().unwrap();
                        must_not_be_open(repo, "modesty/shop-1").unwrap();
                        copy.remove().unwrap();
                    }
                });
            }
        });
    }

    #[test]
    fn the_same_line_changed_twice_goes_back_to_the_helper() {
        let (_dir, repo) = repo();
        let (a, b) = (copy(&repo, 1), copy(&repo, 2));
        std::fs::write(a.folder.join("a.txt"), "from a\n").unwrap();
        std::fs::write(b.folder.join("a.txt"), "from b\n").unwrap();
        assert!(a.join("first").unwrap() && a.hand_in().unwrap());
        assert!(!b.join("second").unwrap());
        assert_eq!(
            std::fs::read_to_string(b.folder.join("a.txt")).unwrap(),
            "from b\n"
        );

        // The helper merges and leaves it half done, then finishes it.
        assert!(git(&b.dir, &["merge", "modesty/shop-1"]).is_err());
        assert!(!b.join("second").unwrap());
        assert!(git(&b.dir, &["merge", "modesty/shop-1"]).is_err());
        std::fs::write(b.folder.join("a.txt"), "from a and b\n").unwrap();
        git(&b.dir, &["add", "-A"]).unwrap();
        assert!(b.join("second").unwrap() && b.hand_in().unwrap());
    }

    #[test]
    fn nothing_of_the_owner_is_lost() {
        let (_dir, repo) = repo();
        let a = copy(&repo, 1);
        std::fs::write(a.folder.join("a.txt"), "from a\n").unwrap();
        assert!(a.join("first").unwrap() && a.hand_in().unwrap());
        std::fs::write(repo.join("app/a.txt"), "mine\n").unwrap();
        let e = take_over(&repo, "modesty/shop-1", "Shop").unwrap_err();
        assert!(e.to_string().contains("not committed"), "{e}");
        git(&repo, &["commit", "-am", "mine"]).unwrap();
        let e = take_over(&repo, "modesty/shop-1", "Shop").unwrap_err();
        assert!(e.to_string().contains("nothing was changed"), "{e}");
        assert_eq!(
            std::fs::read_to_string(repo.join("app/a.txt")).unwrap(),
            "mine\n"
        );
        // What a helper left behind keeps its copy.
        std::fs::write(a.folder.join("later.txt"), "x").unwrap();
        assert!(a.remove().is_err() && a.folder.join("later.txt").exists());
    }

    #[test]
    fn a_title_makes_a_plain_name() {
        assert_eq!(
            slug("Küche & Bad: neu machen, bitte", "ab-cdefgh"),
            "k-che-bad-neu-abcdef"
        );
        assert_eq!(slug("***", "abcdefgh"), "abcdef");
    }
}
