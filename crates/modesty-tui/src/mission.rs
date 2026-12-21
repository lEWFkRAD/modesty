use super::*;
#[test]
fn focus_retains_selection() {
    let mut s = AppState::default();
    s.mission.selected = Some("t:2".into());
    s.mission.scroll = 4;
    focus(&mut s);
    assert_eq!(s.mission.selected.as_deref(), Some("t:2"));
    assert_eq!(s.mission.scroll, 4);
}
use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use std::cell::RefCell;
#[derive(Clone, Debug, Default)]
pub(crate) struct Mission {
    pub focused: bool,
    pub selected: Option<String>,
    pub scroll: usize,
    pub hits: RefCell<Vec<(Rect, String)>>,
}
pub(crate) fn focus(s: &mut AppState) {
    s.mission.focused = true;
    if s.mission.selected.is_none() {
        s.mission.selected = s.mission.hits.borrow().first().map(|x| x.1.clone());
    }
}
pub(crate) async fn mouse(s: &mut AppState, m: MouseEvent, rt: &ModestyRuntime) -> bool {
    if s.modal.is_some() {
        return false;
    }
    let hit = s
        .mission
        .hits
        .borrow()
        .iter()
        .find(|(r, _)| r.contains((m.column, m.row).into()))
        .map(|x| x.1.clone());
    let Some(id) = hit else {
        if matches!(m.kind, MouseEventKind::Down(_)) {
            s.mission.focused = false;
        }
        return false;
    };
    match m.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            s.mission.focused = true;
            if s.mission.selected.as_ref() != Some(&id) {
                s.mission.scroll = 0;
            }
            s.mission.selected = Some(id);
            key(s, KeyCode::Enter, rt).await
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            focus(s);
            key(
                s,
                if m.kind == MouseEventKind::ScrollUp {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                },
                rt,
            )
            .await
        }
        _ => false,
    }
}
pub(crate) async fn key(s: &mut AppState, k: KeyCode, rt: &ModestyRuntime) -> bool {
    if !s.mission.focused || s.modal.is_some() {
        return false;
    }
    let ids: Vec<_> = s
        .mission
        .hits
        .borrow()
        .iter()
        .map(|x| x.1.clone())
        .collect();
    let pos = ids
        .iter()
        .position(|id| Some(id) == s.mission.selected.as_ref())
        .unwrap_or(0);
    match k {
        KeyCode::Esc => s.mission.focused = false,
        KeyCode::PageDown => s.mission.scroll = s.mission.scroll.saturating_add(3),
        KeyCode::PageUp => s.mission.scroll = s.mission.scroll.saturating_sub(3),
        KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') => {
            let next = if matches!(k, KeyCode::Up | KeyCode::Char('k')) {
                pos.saturating_sub(1)
            } else {
                (pos + 1).min(ids.len().saturating_sub(1))
            };
            s.mission.selected = ids.get(next).cloned();
            s.mission.scroll = 0;
        }
        KeyCode::Enter => {
            if let Some(id) = s
                .mission
                .selected
                .as_deref()
                .and_then(|v| v.strip_prefix("a:"))
            {
                if let Some(selected) = s.session_subagents.iter().position(|a| a.id == id) {
                    let detail = rt.inspect_subagent(id, 120, true).await.ok().map(Box::new);
                    s.modal = Some(ActiveModal::Subagents {
                        items: s.session_subagents.clone(),
                        selected,
                        scope_all: false,
                        detail,
                        tab: 0,
                        scroll: 0,
                        input_mode: SubagentModalInput::None,
                        input_buf: String::new(),
                    });
                }
            }
        }
        _ => return false,
    }
    true
}
