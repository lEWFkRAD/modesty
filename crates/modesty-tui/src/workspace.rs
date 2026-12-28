//! Local-only composer recovery. A stale window cannot overwrite a newer draft.
use super::{load_session_into_state, ActiveModal, AppState, PastedChunk};
use crate::{sanitize_single_line, sanitize_terminal_text};
use anyhow::{ensure, Result};
use modesty_core::{ModestyRuntime, SessionStore, SessionSummary};
use serde_json::{json, Value};
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(crate) struct Workspace {
    key: Option<String>,
    saved: Value,
    pub(crate) query: String,
    pub(crate) archived: bool,
    rows: Vec<SessionSummary>,
}
fn scope(s: &AppState) -> Option<String> {
    s.active_scope.as_ref().map(|a| a.name.clone())
}
fn key(s: &AppState) -> Option<String> {
    Some(json!([s.session_id.as_ref()?, scope(s)]).to_string())
}
async fn update(
    rt: &ModestyRuntime,
    f: impl FnOnce(&mut Value) -> Result<()> + Send + 'static,
) -> Result<Value> {
    let dir = rt.data_dir_path();
    tokio::task::spawn_blocking(move || {
        let raw = SessionStore::tui_workspace(&dir, |text| {
            ensure!(text.len() <= 4 << 20);
            let mut v: Value = serde_json::from_str(text)?;
            ensure!(v.is_object());
            f(&mut v)?;
            let map = v.as_object_mut().unwrap();
            map.retain(|_, x| x != &json!({}));
            ensure!(map.len() <= 512);
            *text = serde_json::to_string(&v)?;
            Ok(())
        })?;
        Ok(serde_json::from_str(&raw)?)
    })
    .await?
}
fn snapshot(s: &AppState) -> Result<Value> {
    if s.input.is_empty() {
        return Ok(Value::Null);
    }
    ensure!(
        s.pasted_chunks.len() <= 64
            && s.input.len()
                + s.pasted_chunks
                    .iter()
                    .map(|p| p.content.len())
                    .sum::<usize>()
                <= 524288
    );
    let chunks: Vec<_> = s
        .pasted_chunks
        .iter()
        .filter(|p| s.input.contains(&p.placeholder))
        .map(|p| (&p.placeholder, &p.content))
        .collect();
    Ok(json!([s.input, s.cursor, s.next_paste_id, chunks]))
}
fn apply(s: &mut AppState, v: &Value) -> Result<()> {
    if v.is_null() {
        return Ok(());
    }
    let (text, cursor, next, chunks): (String, usize, u32, Vec<(String, String)>) =
        serde_json::from_value(v.clone())?;
    ensure!(
        next > 0
            && next < u32::MAX
            && text.len() + chunks.iter().map(|p| p.1.len()).sum::<usize>() <= 524288
            && chunks.len() <= 64
            && sanitize_terminal_text(&text) == text
    );
    let mut pastes = Vec::new();
    for (placeholder, content) in chunks {
        ensure!(
            placeholder.starts_with("[Pasted #")
                && placeholder.len() <= 80
                && text.contains(&placeholder)
                && sanitize_terminal_text(&content) == content
        );
        pastes.push(PastedChunk {
            placeholder,
            content,
        });
    }
    s.cursor = cursor.min(text.graphemes(true).count());
    s.input = text;
    s.pasted_chunks = pastes;
    s.next_paste_id = next;
    Ok(())
}
pub(crate) async fn restore(s: &mut AppState, rt: &ModestyRuntime) {
    s.workspace.key = None;
    s.workspace.saved = Value::Null;
    let Some(k) = key(s) else { return };
    if !s.input.is_empty() {
        return;
    }
    if let Ok(v) = update(rt, |_| Ok(())).await {
        let Some(id) = s.session_id.as_deref() else {
            return;
        };
        if rt.active_scope_name(Some(id)).await != scope(s)
            || !rt.sessions.session_exists(id).await.unwrap_or(false)
        {
            return;
        }
        let draft = &v[&k]["draft"];
        if apply(s, draft).is_ok() {
            s.workspace.key = Some(k);
            s.workspace.saved = draft.clone();
            if !draft.is_null() {
                s.set_toast_status(
                    "Draft recovered · review before sending",
                    std::time::Duration::from_secs(5),
                );
            }
            return;
        }
    }
    s.set_toast_status(
        "Draft recovery unavailable",
        std::time::Duration::from_secs(5),
    );
}
async fn save(s: &mut AppState, rt: &ModestyRuntime) -> Result<()> {
    let new = snapshot(s)?;
    if s.workspace.key.is_none() && new.is_null() {
        return Ok(());
    }
    let k = key(s).ok_or_else(|| anyhow::anyhow!("no session"))?;
    // Restore may have missed the lock. Never load over an in-progress edit.
    // Initialise against an empty baseline; the locked comparison below rejects
    // a different existing draft, including writes racing this checkpoint.
    if s.workspace.key.is_none() {
        ensure!(
            rt.sessions
                .session_exists(s.session_id.as_deref().unwrap_or_default())
                .await?
        );
        ensure!(rt.active_scope_name(s.session_id.as_deref()).await == scope(s));
        s.workspace.key = Some(k.clone());
        s.workspace.saved = Value::Null;
    }
    ensure!(s.workspace.key.as_ref() == Some(&k));
    if new == s.workspace.saved {
        return Ok(());
    }
    ensure!(rt.active_scope_name(s.session_id.as_deref()).await == scope(s));
    let old = s.workspace.saved.clone();
    let draft = new.clone();
    update(rt, move |v| {
        ensure!(v[&k]["draft"] == old);
        if draft.is_null() {
            if let Some(m) = v[&k].as_object_mut() {
                m.remove("draft");
            }
        } else {
            v[&k]["draft"] = draft;
        }
        Ok(())
    })
    .await?;
    s.workspace.saved = new;
    Ok(())
}
pub(crate) async fn checkpoint(s: &mut AppState, rt: &ModestyRuntime) -> bool {
    if save(s, rt).await.is_ok() {
        return true;
    }
    s.set_toast_status(
        "Draft not saved · copy your text, clear with Esc and reopen to load the saved version",
        std::time::Duration::from_secs(5),
    );
    false
}
pub(crate) async fn leave(s: &mut AppState, rt: &ModestyRuntime) -> bool {
    if !s.pending_images.is_empty() || s.is_streaming() || !s.pending_queue.is_empty() {
        s.push_system("Finish this turn or remove pending attachments before switching.");
        return false;
    }
    checkpoint(s, rt).await
}
pub(crate) fn filter(s: &mut AppState) {
    let q = s.workspace.query.to_lowercase();
    let sessions: Vec<_> = s
        .workspace
        .rows
        .iter()
        .filter(|r| r.title.to_lowercase().contains(&q) || r.id.to_lowercase().contains(&q))
        .cloned()
        .collect();
    let selected = if q.is_empty() {
        sessions
            .iter()
            .position(|x| Some(&x.id) == s.session_id.as_ref())
            .unwrap_or(0)
    } else {
        0
    };
    s.modal = Some(ActiveModal::SessionPicker { sessions, selected });
}
async fn picker(s: &mut AppState, rt: &ModestyRuntime, archived: bool, q: &str) -> Result<()> {
    let v = update(rt, |_| Ok(())).await?;
    let mut rows = rt.sessions.list_sessions_paged(2000, 0).await?;
    let fallback = rt.active_scope_name(None).await;
    rows.retain_mut(|r| {
        let meta = &v[json!([r.id, r.scope.as_ref().or(fallback.as_ref())]).to_string()];
        // Put away here, or on a phone.
        if (meta["archive"] == true || r.archived) != archived {
            return false;
        }
        if !meta["draft"].is_null() {
            r.title = format!("[draft] {}", r.title);
        }
        if let Some(pin) = meta["pin"].as_str() {
            r.title = format!("★ {pin} · {}", r.title);
        }
        true
    });
    rows.sort_by_key(|r| !r.title.starts_with('★'));
    s.workspace.rows = rows;
    s.workspace.archived = archived;
    s.workspace.query = q.chars().take(96).collect();
    filter(s);
    Ok(())
}
async fn run(s: &mut AppState, rt: &Arc<ModestyRuntime>, cmd: &str, arg: &str) -> Result<()> {
    match cmd {
        "/sessions" | "/reopen" => return picker(s, rt, cmd == "/reopen", arg).await,
        "/edit" => {
            let back = if arg.is_empty() { 1 } else { arg.parse()? };
            ensure!(leave(s, rt).await);
            let source = s
                .session_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("session"))?;
            let (id, text) = rt
                .sessions
                .branch_before_prompt(source, back, scope(s))
                .await?;
            load_session_into_state(s, rt, &id).await;
            ensure!(s.session_id.as_ref() == Some(&id));
            s.set_input(sanitize_terminal_text(&text));
            checkpoint(s, rt).await;
            s.push_system("Editing in a new branch · original unchanged · not sent");
        }
        _ => {
            let k = key(s).ok_or_else(|| anyhow::anyhow!("session"))?;
            ensure!(arg.len() <= 128 && sanitize_single_line(arg) == arg);
            let name = arg.to_owned();
            let op = cmd.to_owned();
            // The phones show the same chats as put away.
            if let (Some(id), "/archive" | "/unarchive") = (s.session_id.as_deref(), cmd) {
                rt.sessions
                    .set_session_archived(id, cmd == "/archive")
                    .await?;
            }
            update(rt, move |v| {
                match op.as_str() {
                    "/pin" => {
                        ensure!(!name.is_empty());
                        v[&k]["pin"] = json!(name);
                    }
                    "/archive" => v[&k]["archive"] = json!(true),
                    "/unpin" | "/unarchive" => {
                        if let Some(m) = v[&k].as_object_mut() {
                            m.remove(if op == "/unpin" { "pin" } else { "archive" });
                        }
                    }
                    _ => anyhow::bail!("unknown command"),
                };
                Ok(())
            })
            .await?;
            s.push_system(format!("Session updated · {cmd}"));
        }
    }
    Ok(())
}
pub(crate) async fn command(s: &mut AppState, rt: &Arc<ModestyRuntime>, cmd: &str, arg: &str) {
    if let Err(err) = run(s, rt, cmd, arg.trim()).await {
        if cmd == "/edit" && err.to_string().starts_with("Cannot branch an image prompt") {
            s.push_system("Image prompt: /edit is text-only. Original unchanged. Start a new session and reattach the images.");
            return;
        }
        s.push_system("Session action failed · check storage, /pin NAME or /edit N (1 = latest)");
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn encrypted_recovery_and_branch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = modesty_core::ModestyConfig {
            data_dir: dir.path().display().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory())?;
        let id = rt.sessions.create_session("fixture").await?;
        for text in ["first", "second"] {
            let msg = serde_json::from_value(json!({"role":"user","content":text}))?;
            rt.sessions.append_message(&id, &msg).await?;
        }
        let mut s = AppState::default();
        load_session_into_state(&mut s, &rt, &id).await;
        s.insert_pasted(&"private-fixture".repeat(500));
        s.cursor = 2;
        save(&mut s, &rt).await?;
        run(&mut s, &rt, "/pin", "Example").await?;
        run(&mut s, &rt, "/archive", "").await?;
        run(&mut s, &rt, "/reopen", "example").await?;
        assert!(
            matches!(s.modal,Some(ActiveModal::SessionPicker{ref sessions,..}) if sessions.len()==1)
        );
        let raw = std::fs::read_to_string(dir.path().join("tui-workspace-v1/vault.enc"))?;
        assert!(!raw.contains("private-fixture"));
        drop(s);
        let mut s = AppState::default();
        load_session_into_state(&mut s, &rt, &id).await;
        assert_eq!(s.cursor, 2);
        assert_eq!(s.expand_input(), "private-fixture".repeat(500));
        run(&mut s, &rt, "/edit", "1").await?;
        assert_eq!(s.input, "second");
        assert_eq!(
            rt.sessions
                .get_messages(s.session_id.as_ref().unwrap())
                .await?
                .len(),
            1
        );
        assert_eq!(rt.sessions.get_messages(&id).await?.len(), 2);
        load_session_into_state(&mut s, &rt, &id).await;
        assert_eq!(s.cursor, 2);
        s.clear_input();
        save(&mut s, &rt).await?;
        Ok(())
    }
    #[tokio::test]
    async fn locked_restore_recovers_without_overwriting_a_conflict() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = modesty_core::ModestyConfig {
            data_dir: dir.path().display().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory())?;
        let id = rt.sessions.create_session("lock test").await?;
        let root = dir.path().join("tui-workspace-v1");
        std::fs::create_dir_all(&root)?;
        let lock = std::fs::File::create(root.join("lock"))?;
        let fresh = || AppState {
            session_id: Some(id.clone()),
            ..Default::default()
        };
        let mut s = fresh();
        lock.lock()?;
        restore(&mut s, &rt).await;
        assert!(s.workspace.key.is_none());
        lock.unlock()?;
        s.set_input("first window".into());
        assert!(leave(&mut s, &rt).await);
        let mut other = fresh();
        lock.lock()?;
        restore(&mut other, &rt).await;
        lock.unlock()?;
        other.set_input("other window".into());
        assert!(!leave(&mut other, &rt).await);
        assert_eq!(other.input, "other window");
        let mut check = fresh();
        restore(&mut check, &rt).await;
        assert_eq!(check.input, "first window");
        Ok(())
    }
    #[tokio::test]
    async fn restore_waits_out_a_brief_lock() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = modesty_core::ModestyConfig {
            data_dir: dir.path().display().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory())?;
        let id = rt.sessions.create_session("brief lock").await?;
        let fresh = || AppState {
            session_id: Some(id.clone()),
            ..Default::default()
        };
        let mut s = fresh();
        restore(&mut s, &rt).await;
        s.set_input("unsent draft".into());
        assert!(leave(&mut s, &rt).await);
        let lock = std::fs::File::create(dir.path().join("tui-workspace-v1/lock"))?;
        lock.lock()?;
        let holder = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(lock);
        });
        let mut again = fresh();
        restore(&mut again, &rt).await;
        assert_eq!(again.input, "unsent draft");
        holder.join().unwrap();
        Ok(())
    }
    #[tokio::test]
    async fn image_edit_refuses_before_branch_creation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = modesty_core::ModestyConfig {
            data_dir: dir.path().display().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory())?;
        let id = rt.sessions.create_session("image fixture").await?;
        let m = serde_json::from_value(
            json!({"role":"user","content":"describe","images":["data:image/png;base64,YWJj"]}),
        )?;
        rt.sessions.append_message(&id, &m).await?;
        let count = rt.sessions.list_sessions().await?.len();
        assert!(rt
            .sessions
            .branch_before_prompt(&id, 1, None)
            .await
            .is_err());
        assert_eq!(rt.sessions.list_sessions().await?.len(), count);
        Ok(())
    }
    #[test]
    fn bounds() {
        let mut s = AppState::default();
        s.set_input("x".repeat(524289));
        assert!(snapshot(&s).is_err());
        assert!(apply(&mut s, &json!(["bad", 0, 0, []])).is_err());
    }
}
