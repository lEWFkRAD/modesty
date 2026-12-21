//! Key handling for Command Palette (`Ctrl+P`) and Live Theme Picker (`/theme`).

use super::{handle_command, open_artifacts_modal};
use crate::palette_search::{PaletteAction, ALL_TUI_THEMES};
use crate::{load_session_into_state, persist_model_thinking, ActiveModal, AppState};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use modesty_core::{ModestyRuntime, StreamEvent};
use std::sync::Arc;

pub(super) async fn handle_palette_modal_key(
    state: &mut AppState,
    modal: ActiveModal,
    key: KeyEvent,
    runtime: &Arc<ModestyRuntime>,
    ev_tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
) {
    match modal {
        ActiveModal::ThemePicker {
            mut selected,
            prev_theme,
        } => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    state.theme = prev_theme;
                    return;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    selected = selected.saturating_sub(1);
                    if let Some(&t) = ALL_TUI_THEMES.get(selected) {
                        state.theme = t;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if selected + 1 < ALL_TUI_THEMES.len() {
                        selected += 1;
                    }
                    if let Some(&t) = ALL_TUI_THEMES.get(selected) {
                        state.theme = t;
                    }
                }
                KeyCode::Enter => {
                    if let Some(&t) = ALL_TUI_THEMES.get(selected) {
                        state.theme = t;
                        state.push_system(format!("◐ Theme switched to {}", t.as_str()));
                    }
                    return;
                }
                _ => {}
            }
            state.modal = Some(ActiveModal::ThemePicker {
                selected,
                prev_theme,
            });
        }
        ActiveModal::CommandPalette(mut pm) => {
            match key.code {
                KeyCode::Esc => {
                    state.theme = pm.prev_theme;
                    return;
                }
                KeyCode::Up => {
                    pm.selected = pm.selected.saturating_sub(1);
                    preview_selected_theme(state, &pm);
                }
                KeyCode::Down => {
                    let count = pm.filtered_indices().len();
                    if pm.selected + 1 < count {
                        pm.selected += 1;
                    }
                    preview_selected_theme(state, &pm);
                }
                KeyCode::Backspace => {
                    pm.query.pop();
                    pm.selected = 0;
                    preview_selected_theme(state, &pm);
                }
                KeyCode::Enter => {
                    let action = pm.selected_entry().map(|e| e.action.clone());
                    let prev_theme = pm.prev_theme;
                    if let Some(act) = action {
                        match act {
                            PaletteAction::SwitchTheme(t) => {
                                state.theme = t;
                                state.push_system(format!("◐ Theme switched to {}", t.as_str()));
                            }
                            PaletteAction::RunCommand(cmd) => {
                                state.theme = prev_theme;
                                handle_command(state, &cmd, runtime, ev_tx).await;
                            }
                            PaletteAction::SwitchModel(model_id) => {
                                state.theme = prev_theme;
                                runtime.set_model(&model_id).await;
                                state.active_model = model_id.clone();
                                persist_model_thinking(runtime).await;
                                state.push_system(format!("✦ Switched model to {model_id}"));
                            }
                            PaletteAction::SwitchSession(sid) => {
                                state.theme = prev_theme;
                                load_session_into_state(state, runtime, &sid).await;
                            }
                            PaletteAction::OpenArtifact(idx) => {
                                state.theme = prev_theme;
                                open_artifacts_modal(state, runtime, None, false).await;
                                if let Some(ActiveModal::Artifacts(ref mut art)) = state.modal {
                                    art.select_index(idx);
                                }
                            }
                            PaletteAction::ToggleSplit => {
                                state.theme = prev_theme;
                                state.dark.layout = "focus";
                                state.sidebar_visible = false;
                                state.split_pane.visible = !state.split_pane.visible;
                            }
                            PaletteAction::OpenSearch => {
                                state.theme = prev_theme;
                                state.search.open(None);
                            }
                        }
                    } else {
                        state.theme = prev_theme;
                    }
                    return;
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    pm.query.push(c);
                    pm.selected = 0;
                    preview_selected_theme(state, &pm);
                }
                _ => {}
            }
            state.modal = Some(ActiveModal::CommandPalette(pm));
        }
        other => {
            state.modal = Some(other);
        }
    }
}

fn preview_selected_theme(state: &mut AppState, pm: &crate::palette_search::PaletteModalState) {
    if let Some(entry) = pm.selected_entry() {
        if let PaletteAction::SwitchTheme(t) = entry.action {
            state.theme = t;
            return;
        }
    }
    state.theme = pm.prev_theme;
}
