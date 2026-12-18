//! Atomic unified diff parser, path-confinement validator, and rollback-capable applier.

use crate::audit::sha256_hex;
use crate::policy::normalize_lexical;
use anyhow::{anyhow, Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Unified diff application
// ---------------------------------------------------------------------------

struct Hunk {
    old_start: usize,
    old_count: Option<usize>,
    new_count: Option<usize>,
    body: Vec<String>,
}

struct FileDiff {
    path: PathBuf,
    is_deleted: bool,
    hunks: Vec<Hunk>,
}

fn strip_fences_and_badges(diff: &str) -> String {
    // Only strip outer wrapper fences / SHADOW DIFF headers outside the diff body,
    // never context lines inside hunks that happen to contain markdown ``` fences.
    let mut lines: Vec<&str> = diff.lines().collect();
    while let Some(first) = lines.first() {
        let t = first.trim();
        if t.is_empty()
            || t.starts_with("```")
            || (t.starts_with("SHADOW DIFF") && !t.starts_with("--- "))
        {
            lines.remove(0);
        } else {
            break;
        }
    }
    while let Some(last) = lines.last() {
        let t = last.trim();
        if t.is_empty() || t.starts_with("```") {
            lines.pop();
        } else {
            break;
        }
    }
    lines.join("\n")
}

fn parse_hunk_header(line: &str) -> Option<(usize, Option<usize>, Option<usize>)> {
    // @@ -old_start[,old_len] +new_start[,new_len] @@
    let rest = line.strip_prefix("@@")?;
    let rest = rest.split("@@").next()?;
    let mut parts = rest.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let mut old_it = old.split(',');
    let start: usize = old_it.next()?.parse().ok()?;
    let old_count: Option<usize> = match old_it.next() {
        Some(c) => Some(c.parse().ok()?),
        None => Some(1),
    };
    let new_count: Option<usize> = parts.next().and_then(|new_part| {
        let np = new_part.strip_prefix('+')?;
        let mut new_it = np.split(',');
        let _new_start: usize = new_it.next()?.parse().ok()?;
        match new_it.next() {
            Some(c) => c.parse().ok(),
            None => Some(1),
        }
    });
    Some((start, old_count, new_count))
}

fn clean_diff_header_path(raw: &str, strip_prefix: &str) -> String {
    let trimmed = raw.split('\t').next().unwrap_or(raw).trim();
    if trimmed == "/dev/null" {
        return "/dev/null".to_string();
    }
    trimmed
        .strip_prefix(strip_prefix)
        .unwrap_or(trimmed)
        .to_string()
}

fn parse_diff(diff: &str) -> Result<Vec<FileDiff>> {
    let cleaned = strip_fences_and_badges(diff);
    let mut files: Vec<FileDiff> = Vec::new();
    let mut cur: Option<FileDiff> = None;
    let mut cur_hunk: Option<usize> = None;
    let mut rem_old: usize = 0;
    let mut rem_new: usize = 0;

    for line in cleaned.lines() {
        // While inside a hunk whose declared old/new line counts have not been exhausted,
        // consume valid hunk lines verbatim so code lines starting with `---`, `+++`, `@@`,
        // `diff --git`, or `index ` cannot corrupt the parser state.
        let in_counted_hunk = cur_hunk.is_some() && (rem_old > 0 || rem_new > 0);
        if in_counted_hunk {
            if let (Some(f), Some(idx)) = (cur.as_mut(), cur_hunk) {
                if line.starts_with("\\ No newline at end of file") {
                    f.hunks[idx].body.push(line.to_string());
                    continue;
                }
                if line.starts_with('+') && rem_new > 0 {
                    rem_new -= 1;
                    f.hunks[idx].body.push(line.to_string());
                    continue;
                }
                if line.starts_with('-') && rem_old > 0 {
                    rem_old -= 1;
                    f.hunks[idx].body.push(line.to_string());
                    continue;
                }
                if (line.starts_with(' ') || line.is_empty()) && rem_old > 0 && rem_new > 0 {
                    rem_old -= 1;
                    rem_new -= 1;
                    f.hunks[idx].body.push(line.to_string());
                    continue;
                }
            }
        }

        if line.starts_with("diff --git ") {
            if let Some(f) = cur.take() {
                files.push(f);
            }
            cur_hunk = None;
            rem_old = 0;
            rem_new = 0;
        } else if let Some(rest) = line.strip_prefix("--- ") {
            if let Some(f) = cur.take() {
                files.push(f);
            }
            let old_raw = clean_diff_header_path(rest, "a/");
            let old_path = if old_raw == "/dev/null" || old_raw.is_empty() {
                PathBuf::new()
            } else {
                PathBuf::from(old_raw)
            };
            cur = Some(FileDiff {
                path: old_path,
                is_deleted: false,
                hunks: Vec::new(),
            });
            cur_hunk = None;
            rem_old = 0;
            rem_new = 0;
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            if let Some(f) = cur.as_mut() {
                let new_raw = clean_diff_header_path(rest, "b/");
                if new_raw == "/dev/null" {
                    f.is_deleted = true;
                    // Keep f.path captured from the preceding `--- a/...` line.
                } else if !new_raw.is_empty() {
                    f.path = PathBuf::from(new_raw);
                }
            }
            cur_hunk = None;
            rem_old = 0;
            rem_new = 0;
        } else if line.starts_with("@@") {
            if let Some(f) = cur.as_mut() {
                if let Some((start, old_c, new_c)) = parse_hunk_header(line) {
                    f.hunks.push(Hunk {
                        old_start: start,
                        old_count: old_c,
                        new_count: new_c,
                        body: Vec::new(),
                    });
                    cur_hunk = Some(f.hunks.len() - 1);
                    rem_old = old_c.unwrap_or(0);
                    rem_new = new_c.unwrap_or(0);
                }
            }
        } else if cur_hunk.is_some()
            && (line.starts_with("index ")
                || line.starts_with("new file mode ")
                || line.starts_with("deleted file mode ")
                || line.starts_with("old mode ")
                || line.starts_with("new mode ")
                || line.starts_with("similarity index ")
                || line.starts_with("rename from ")
                || line.starts_with("rename to "))
        {
            cur_hunk = None;
            rem_old = 0;
            rem_new = 0;
        } else if let (Some(f), Some(idx)) = (cur.as_mut(), cur_hunk) {
            if idx < f.hunks.len() {
                f.hunks[idx].body.push(line.to_string());
            }
        }
    }
    if let Some(f) = cur.take() {
        files.push(f);
    }

    Ok(files)
}

fn validate_path(repo_dir: &Path, p: &Path) -> Result<()> {
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => {
                return Err(anyhow!("path traversal not allowed: {:?}", p));
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(anyhow!("absolute path not allowed: {:?}", p));
            }
            _ => {}
        }
    }
    if p.is_absolute() {
        return Err(anyhow!("absolute path not allowed: {:?}", p));
    }
    let canon_repo = fs::canonicalize(repo_dir).context("canonicalizing repo_dir")?;

    // Walk every component from canon_repo down to p, inspecting each prefix with
    // symlink_metadata. Any symlink (including a dangling symlink) MUST resolve
    // cleanly inside canon_repo or we fail closed.
    let mut cur = canon_repo.clone();
    for comp in p.components() {
        let std::path::Component::Normal(seg) = comp else {
            continue;
        };
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = fs::canonicalize(&cur).map_err(|e| {
                        anyhow!(
                            "symlink path cannot be resolved safely (dangling or invalid symlink): {:?}: {}",
                            p,
                            e
                        )
                    })?;
                    if !resolved.starts_with(&canon_repo) {
                        return Err(anyhow!(
                            "symlink path escapes repo_dir: {:?} -> {:?}",
                            p,
                            resolved
                        ));
                    }
                    cur = resolved;
                } else {
                    let resolved = fs::canonicalize(&cur)
                        .map_err(|e| anyhow!("failed to canonicalize path {:?}: {}", p, e))?;
                    if !resolved.starts_with(&canon_repo) {
                        return Err(anyhow!("path escapes repo_dir: {:?} -> {:?}", p, resolved));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Component does not yet exist; parent was already validated inside canon_repo.
            }
            Err(e) => {
                return Err(anyhow!("failed to inspect path component {:?}: {}", cur, e));
            }
        }
    }
    Ok(())
}

fn apply_hunks_to_content(original: &str, hunks: &[Hunk]) -> Result<String> {
    let had_trailing_newline = original.ends_with('\n');
    let mut lines: Vec<String> = original.lines().map(|s| s.to_string()).collect();
    let mut offset: isize = 0;
    let mut suppress_trailing_newline = false;

    for (hunk_idx, hunk) in hunks.iter().enumerate() {
        let mut expected_old: Vec<String> = Vec::new();
        let mut new_lines: Vec<String> = Vec::new();
        let mut last_was_add = false;

        for body_line in &hunk.body {
            if body_line.starts_with("\\ No newline at end of file") {
                if last_was_add && hunk_idx + 1 == hunks.len() {
                    suppress_trailing_newline = true;
                }
                continue;
            }
            if let Some(added) = body_line.strip_prefix('+') {
                new_lines.push(added.to_string());
                last_was_add = true;
            } else if let Some(removed) = body_line.strip_prefix('-') {
                expected_old.push(removed.to_string());
                last_was_add = false;
            } else if let Some(ctx) = body_line.strip_prefix(' ') {
                expected_old.push(ctx.to_string());
                new_lines.push(ctx.to_string());
                last_was_add = false;
            } else if body_line.is_empty() {
                expected_old.push(String::new());
                new_lines.push(String::new());
                last_was_add = false;
            } else {
                return Err(anyhow!(
                    "malformed diff line in hunk {}: {:?}",
                    hunk_idx + 1,
                    body_line
                ));
            }
        }

        let raw_start: isize = if hunk.old_start == 0 {
            offset.max(0)
        } else {
            (hunk.old_start as isize - 1) + offset
        };

        let mut applied_fuzz_delta: isize = 0;
        let start = if expected_old.is_empty() {
            if raw_start < 0 || (raw_start as usize) > lines.len() {
                return Err(anyhow!(
                    "hunk {} insertion line {} out of bounds (file has {} lines)",
                    hunk_idx + 1,
                    hunk.old_start,
                    lines.len()
                ));
            }
            raw_start as usize
        } else {
            const FUZZ_DELTAS: [isize; 7] = [0, 1, -1, 2, -2, 3, -3];
            let mut matched: Option<(usize, isize)> = None;
            for delta in FUZZ_DELTAS {
                let cand = raw_start + delta;
                if cand < 0 {
                    continue;
                }
                let pos = cand as usize;
                if pos + expected_old.len() <= lines.len()
                    && lines[pos..pos + expected_old.len()]
                        .iter()
                        .zip(expected_old.iter())
                        .all(|(actual, exp)| actual == exp)
                {
                    matched = Some((pos, delta));
                    break;
                }
            }
            let (pos, delta) = matched.ok_or_else(|| {
                anyhow!(
                    "hunk {} context mismatch at old line {} (adjusted line {}): expected {:?}",
                    hunk_idx + 1,
                    hunk.old_start,
                    raw_start + 1,
                    expected_old.first().map(|s| s.as_str()).unwrap_or("")
                )
            })?;
            applied_fuzz_delta = delta;
            pos
        };

        let _ = (hunk.old_count, hunk.new_count);
        let old_len = expected_old.len();
        let new_len = new_lines.len();
        lines.splice(start..start + old_len, new_lines);
        offset += applied_fuzz_delta + (new_len as isize - old_len as isize);
    }

    let mut out = lines.join("\n");
    if !lines.is_empty()
        && !suppress_trailing_newline
        && (had_trailing_newline || original.is_empty())
    {
        out.push('\n');
    }
    Ok(out)
}

pub(crate) fn write_file_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(".{base}.{}.tmp", Uuid::new_v4()));
    let existing_perms = fs::symlink_metadata(path).ok().map(|m| m.permissions());
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    let mut f = opts.open(&tmp)?;
    if let Err(e) = f.write_all(content).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Some(perms) = existing_perms {
        let _ = f.set_permissions(perms);
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn apply_unified_diff(
    repo_dir: &Path,
    diff_text: &str,
    backup_dir: Option<&Path>,
) -> Result<Vec<String>> {
    let files = parse_diff(diff_text)?;
    if files.is_empty() {
        return Err(anyhow!("no file sections found in diff"));
    }

    // Validate paths (and reject duplicate targets) before reading or writing
    let mut seen_targets: HashSet<PathBuf> = HashSet::new();
    for f in &files {
        if f.path.as_os_str().is_empty() {
            return Err(anyhow!("could not determine target path in diff"));
        }
        validate_path(repo_dir, &f.path)?;
        let norm_rel = normalize_lexical(&f.path);
        if !seen_targets.insert(norm_rel.clone()) {
            return Err(anyhow!(
                "duplicate target path in diff is not allowed: {:?}",
                norm_rel
            ));
        }
    }

    // Compute new contents (validate all hunks before mutating any file on disk)
    struct Planned {
        rel_path: PathBuf,
        path: PathBuf,
        original: Option<String>,
        new_content: Option<String>,
    }
    let mut planned: Vec<Planned> = Vec::new();
    for f in &files {
        let full = repo_dir.join(&f.path);
        let original = if full.exists() {
            Some(fs::read_to_string(&full).context("reading file")?)
        } else {
            None
        };
        let new_content = if f.is_deleted {
            if !f.hunks.is_empty() {
                let _ = apply_hunks_to_content(original.as_deref().unwrap_or(""), &f.hunks)?;
            }
            None
        } else {
            Some(apply_hunks_to_content(
                original.as_deref().unwrap_or(""),
                &f.hunks,
            )?)
        };
        planned.push(Planned {
            rel_path: f.path.clone(),
            path: full,
            original,
            new_content,
        });
    }

    // Backup with collision-free relative paths and private 0700/0600 permissions
    if let Some(bd) = backup_dir {
        fs::create_dir_all(bd)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(bd, fs::Permissions::from_mode(0o700));
        }
        let mut used_bak_names: HashSet<String> = HashSet::new();
        for p in &planned {
            if let Some(orig) = &p.original {
                let rel_str = p.rel_path.to_string_lossy();
                let safe_rel = rel_str.replace(['/', '\\'], "__");
                let mut name = if safe_rel.is_empty() {
                    "file".to_string()
                } else {
                    safe_rel
                };
                if !used_bak_names.insert(name.clone()) {
                    let h = sha256_hex(rel_str.as_bytes());
                    name = format!("{name}.{}", &h[..8]);
                }
                let dest = bd.join(format!("{}.bak", name));
                fs::write(&dest, orig)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
                }
            }
        }
    }

    // Write/delete all atomically (breaks hardlinks cleanly); rollback on ANY error
    let mut written: Vec<PathBuf> = Vec::new();
    let mut originals: HashMap<PathBuf, Option<String>> = HashMap::new();
    for p in &planned {
        originals.insert(p.path.clone(), p.original.clone());
    }
    for p in &planned {
        let op_res: Result<()> = (|| {
            // Re-validate immediately before mutating to narrow symlink TOCTOU window
            validate_path(repo_dir, &p.rel_path)?;
            match &p.new_content {
                Some(content) => {
                    if let Some(parent) = p.path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    // Atomic rename replaces file cleanly instead of following hardlinks/in-place truncation
                    write_file_atomic(&p.path, content.as_bytes())?;
                    Ok(())
                }
                None => {
                    if p.path.exists() {
                        fs::remove_file(&p.path)?;
                    }
                    Ok(())
                }
            }
        })();
        if let Err(e) = op_res {
            // Rollback all previously written files in reverse order
            for w in written.iter().rev() {
                if let Some(orig) = originals.get(w) {
                    if let Some(o) = orig {
                        let _ = write_file_atomic(w, o.as_bytes());
                    } else {
                        let _ = fs::remove_file(w);
                    }
                }
            }
            return Err(anyhow!("write failed for {:?}: {}", p.path, e));
        }
        written.push(p.path.clone());
    }

    Ok(written
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect())
}
