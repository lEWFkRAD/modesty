//! Keyboard handling and async pixel rasterization triggers for the Artifact Viewer modal.

use crate::artifacts::render_pixel::rasterize_artifact;
use crate::artifacts::{
    extract_artifacts_from_sessions, extract_artifacts_from_state, load_artifact_from_path,
    ArtifactItem, ArtifactKind, ArtifactModalState, ArtifactRenderEvent, ArtifactViewMode,
    PixelStatus,
};
use crate::selection::copy_to_clipboard;
use crate::{ActiveModal, AppState};
use crossterm::event::{KeyCode, KeyEvent};
use modesty_core::{ChatMessage, ModestyRuntime, SessionSummary};
use std::sync::Arc;
use std::time::Duration;

/// Ensure an async pixel rasterization job is running for the selected artifact when in Pixel mode.
pub(crate) fn ensure_pixel_render_started(state: &mut AppState, art: &mut ArtifactModalState) {
    if art.view_mode != ArtifactViewMode::Pixel {
        return;
    }
    let Some(item) = art.current_item().cloned() else {
        return;
    };
    if !item.kind.supports_pixel() {
        return;
    }
    if art.pixel_cache.contains_key(&item.id) {
        return;
    }
    let Some(tx) = state.artifact_tx.clone() else {
        return;
    };
    let artifact_id = item.id.clone();
    art.insert_pixel_status(artifact_id.clone(), PixelStatus::Loading);
    state.artifact_rendering = true;
    tokio::spawn(async move {
        let result = rasterize_artifact(item).await;
        let _ = tx.send(ArtifactRenderEvent {
            artifact_id,
            result,
        });
    });
}

/// Load all sessions' artifacts asynchronously from the SQLite session store.
pub(crate) async fn load_all_session_artifacts(runtime: &Arc<ModestyRuntime>) -> Vec<ArtifactItem> {
    let sessions = runtime.sessions.list_sessions().await.unwrap_or_default();
    let mut pairs: Vec<(SessionSummary, Vec<ChatMessage>)> = Vec::with_capacity(sessions.len());
    for s in sessions {
        let msgs = runtime
            .sessions
            .get_messages(&s.id)
            .await
            .unwrap_or_default();
        pairs.push((s, msgs));
    }
    tokio::task::spawn_blocking(move || extract_artifacts_from_sessions(&pairs))
        .await
        .unwrap_or_default()
}

pub(super) async fn handle_artifacts_modal_key(
    state: &mut AppState,
    modal: ActiveModal,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
) {
    let ActiveModal::Artifacts(mut art) = modal else {
        state.modal = Some(modal);
        return;
    };

    if matches!(key.code, KeyCode::Char('a' | 'f' | 'r')) {
        art.page = 0;
    }
    match key.code {
        KeyCode::Char('X') => {
            let msg = crate::artifacts::drawer::export(state, &art)
                .map(|p| format!("Saved {}", p.display()))
                .unwrap_or_else(|| "No eligible session outputs or ZIP blocked".into());
            state.set_toast_status(msg, Duration::from_secs(6));
        }
        KeyCode::Char('p' | 'o') => {
            let path = art
                .current_item()
                .and_then(|it| it.file_path.as_ref())
                .filter(|p| p.is_file());
            let msg = match path {
                Some(p) if key.code == KeyCode::Char('p') => {
                    if copy_to_clipboard(&p.display().to_string()).is_ok() {
                        "Copied path"
                    } else {
                        "Clipboard unavailable"
                    }
                }
                Some(p)
                    if p.extension().and_then(|x| x.to_str()).is_some_and(|x| {
                        matches!(
                            x.to_ascii_lowercase().as_str(),
                            "pdf" | "csv" | "png" | "jpg" | "jpeg" | "webp" | "txt" | "md"
                        )
                    }) =>
                {
                    if let Some(mut child) = p.canonicalize().ok().and_then(|p| {
                        std::process::Command::new("/usr/bin/xdg-open")
                            .arg(p)
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn()
                            .ok()
                    }) {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                        "Opening locally"
                    } else {
                        "Opener unavailable"
                    }
                }
                _ => "No supported local file",
            };
            state.set_toast_status(msg, Duration::from_secs(3));
        }
        KeyCode::Char('n' | 'b') => {
            if let Some(it) = art
                .current_item()
                .filter(|it| it.language.as_deref() == Some("pdf"))
            {
                let last = it.content.matches('\x0c').count();
                art.page = if key.code == KeyCode::Char('n') {
                    (art.page + 1).min(last)
                } else {
                    art.page.saturating_sub(1)
                };
                art.scroll_y = 0;
                art.scroll_x = 0;
            }
        }

        KeyCode::Esc | KeyCode::Char('q') => {
            state.artifact_rendering = false;
            return;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if art.fullscreen {
                art.scroll_y = art.scroll_y.saturating_sub(2);
            } else {
                let next = art.selected.saturating_sub(1);
                art.select_index(next);
                ensure_pixel_render_started(state, &mut art);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if art.fullscreen {
                art.scroll_y = art.scroll_y.saturating_add(2);
            } else {
                let next = art.selected.saturating_add(1);
                art.select_index(next);
                ensure_pixel_render_started(state, &mut art);
            }
        }
        KeyCode::Char('[') => {
            let next = art.selected.saturating_sub(1);
            art.select_index(next);
            ensure_pixel_render_started(state, &mut art);
        }
        KeyCode::Char(']') => {
            let next = art.selected.saturating_add(1);
            art.select_index(next);
            ensure_pixel_render_started(state, &mut art);
        }
        KeyCode::PageUp | KeyCode::Char('K') => {
            art.scroll_y = art.scroll_y.saturating_sub(8);
        }
        KeyCode::PageDown | KeyCode::Char('J') => {
            art.scroll_y = art.scroll_y.saturating_add(8);
        }
        KeyCode::Left | KeyCode::Char('h') => {
            art.scroll_x = art.scroll_x.saturating_sub(4);
        }
        KeyCode::Right | KeyCode::Char('l') => {
            art.scroll_x = art.scroll_x.saturating_add(4);
        }
        KeyCode::Home | KeyCode::Char('g') => {
            art.scroll_y = 0;
            art.scroll_x = 0;
        }
        KeyCode::Char('1') => {
            if let Some(item) = art.current_item() {
                if item.kind.supports_pixel() {
                    art.view_mode = ArtifactViewMode::Pixel;
                    art.scroll_x = 0;
                    art.scroll_y = 0;
                    ensure_pixel_render_started(state, &mut art);
                }
            }
        }
        KeyCode::Char('2') => {
            if let Some(item) = art.current_item() {
                if !matches!(item.kind, ArtifactKind::File | ArtifactKind::Code) {
                    art.view_mode = ArtifactViewMode::Reader;
                    art.scroll_x = 0;
                    art.scroll_y = 0;
                }
            }
        }
        KeyCode::Char('3') => {
            if let Some(item) = art.current_item() {
                if item.kind != ArtifactKind::Image {
                    art.view_mode = ArtifactViewMode::Source;
                    art.scroll_x = 0;
                    art.scroll_y = 0;
                }
            }
        }
        KeyCode::Tab | KeyCode::Char('v') => {
            if let Some(item) = art.current_item() {
                let kind = item.kind;
                art.view_mode = art.view_mode.next_for(kind);
                art.scroll_x = 0;
                art.scroll_y = 0;
                ensure_pixel_render_started(state, &mut art);
            }
        }
        KeyCode::Char('+') | KeyCode::Char('=') => {
            if art.view_mode == ArtifactViewMode::Pixel {
                art.zoom_in();
            }
        }
        KeyCode::Char('-') | KeyCode::Char('_') => {
            if art.view_mode == ArtifactViewMode::Pixel {
                art.zoom_out();
            }
        }
        KeyCode::Char('0') => {
            art.zoom_pct = 0;
            art.scroll_x = 0;
            art.scroll_y = 0;
        }
        KeyCode::Char('z') | KeyCode::Enter => {
            art.fullscreen = !art.fullscreen;
        }
        KeyCode::Char('f') => {
            art.filter = art.filter.next();
            art.selected = 0;
            art.scroll_x = 0;
            art.scroll_y = 0;
            art.zoom_pct = 0;
            if let Some(item) = art.current_item() {
                art.view_mode = item.kind.default_view_mode();
            }
            ensure_pixel_render_started(state, &mut art);
        }
        KeyCode::Char('a') => {
            let next_scope_all = !art.scope_all;
            let items = if next_scope_all {
                load_all_session_artifacts(runtime).await
            } else {
                extract_artifacts_from_state(state)
            };
            art.all_items = items;
            art.scope_all = next_scope_all;
            art.selected = 0;
            art.scroll_x = 0;
            art.scroll_y = 0;
            art.zoom_pct = 0;
            if let Some(item) = art.current_item() {
                art.view_mode = item.kind.default_view_mode();
            }
            ensure_pixel_render_started(state, &mut art);
        }
        KeyCode::Char('r') => {
            if let Some(cur) = art.current_item().cloned() {
                art.pixel_cache.remove(&cur.id);
                if let Some(path) = cur.file_path.as_deref() {
                    if let Ok(reloaded) = load_artifact_from_path(
                        path,
                        Some(&cur.title),
                        cur.session_title.as_deref(),
                    ) {
                        if let Some(slot) = art.all_items.iter_mut().find(|a| a.id == cur.id) {
                            *slot = reloaded;
                        }
                    }
                }
                ensure_pixel_render_started(state, &mut art);
            }
        }
        KeyCode::Char('c') => {
            if let Some(cur) = art.current_item() {
                let payload = if cur.content.is_empty() {
                    cur.file_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                } else {
                    cur.content.clone()
                };
                match copy_to_clipboard(&payload) {
                    Ok(()) => state.set_toast_status(
                        format!("✓ Copied {} ({} chars)", cur.title, payload.chars().count()),
                        Duration::from_secs(3),
                    ),
                    Err(e) => state.set_toast_status(
                        format!("⚠ Clipboard copy failed: {e}"),
                        Duration::from_secs(4),
                    ),
                }
            }
        }
        _ => {}
    }

    state.modal = Some(ActiveModal::Artifacts(art));
}
