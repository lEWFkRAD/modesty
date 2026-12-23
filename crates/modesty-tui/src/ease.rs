//! Small, local controls. Only explicit display settings ever reach the preferences file.
use crate::{AppState, Role, StreamEvent, TuiTheme};
use std::{
    collections::VecDeque,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Ease {
    pub take: Option<crate::dictate::Take>,
    pub width: u16,
    pub compact: bool,
    pub bell: bool,
    pub jump: Option<ratatui::layout::Rect>,
    pub unread: usize,
    pub changed: bool,
    undo: Option<(String, usize, Vec<crate::state::PastedChunk>)>,
    notices: VecDeque<(Instant, String)>,
    ring: bool,
}
impl Ease {
    pub fn note(&mut self, msg: &str) {
        if self.notices.len() >= 32 {
            self.notices.pop_front();
        }
        self.notices.push_back((
            Instant::now(),
            crate::truncate_to_width(&crate::sanitize_single_line(msg), 180),
        ));
    }
    pub fn event(&mut self, e: &StreamEvent) {
        let label = match e {
            StreamEvent::Done { .. } => "Reply finished",
            StreamEvent::Error { .. } => "Turn failed",
            StreamEvent::ToolCallPending { .. } => "Approval needed",
            StreamEvent::AskUser { .. } => "Question waiting",
            StreamEvent::SubagentDone { .. } => "Worker finished",
            StreamEvent::FileAttached { .. } => "File attached",
            StreamEvent::ContentDelta { text } if !text.is_empty() => {
                self.changed = true;
                return;
            }
            _ => return,
        };
        self.note(label);
        self.ring = self.bell;
    }
    pub fn ring(&mut self) -> bool {
        std::mem::take(&mut self.ring)
    }
    pub fn reset(&mut self) {
        self.take = None;
        self.undo = None;
        self.notices.clear();
        self.unread = 0;
        self.changed = false;
        self.jump = None;
        self.ring = false;
    }
}
pub(crate) fn clear(s: &mut AppState) {
    s.ease.undo = Some((
        std::mem::take(&mut s.input),
        s.cursor,
        std::mem::take(&mut s.pasted_chunks),
    ));
    s.clear_input();
    s.set_toast_status("Draft cleared · Ctrl+Z restore", Duration::from_secs(3));
}
pub(crate) fn restore(s: &mut AppState) {
    if !s.input.is_empty() {
        return;
    }
    if let Some((v, pos, chunks)) = s.ease.undo.take() {
        s.set_input(v);
        s.cursor = pos.min(s.grapheme_len());
        s.pasted_chunks = chunks;
        s.note_keystroke();
    }
}
pub(crate) fn title(s: &AppState) -> &'static str {
    if s.pending().is_some() || matches!(s.modal, Some(crate::ActiveModal::AskUser { .. })) {
        "Needs input"
    } else if s.audit_report.as_ref().is_some_and(|a| !a.ok) || !s.open_sentinels.is_empty() {
        "Alert"
    } else if s.is_streaming() {
        "Working"
    } else if s.ease.unread > 0 {
        "New output"
    } else {
        "Ready"
    }
}
fn save(s: &AppState, root: &Path) -> std::io::Result<()> {
    let settings = serde_json::json!({"theme":s.theme.as_str(),"motion":s.motion_enabled,"width":s.ease.width,"compact":s.ease.compact,"bell":s.ease.bell,"pulse":s.dark.pulse,"fun":s.dark.fun,"layout":s.dark.layout});
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(settings.to_string().as_bytes())?;
    tmp.persist(root.join("tui-view.json"))?;
    Ok(())
}
pub(crate) fn load(s: &mut AppState, root: &Path) {
    let file = root.join("tui-view.json");
    if !file
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() < 4096)
    {
        return;
    }
    let Some(v) = std::fs::read(file)
        .ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
    else {
        return;
    };
    if let Some(theme) = v["theme"].as_str().and_then(TuiTheme::parse) {
        s.theme = theme;
    }
    s.ease.width = v["width"]
        .as_u64()
        .filter(|n| (32..=80).contains(n))
        .unwrap_or(0) as u16;
    s.motion_enabled = v["motion"].as_bool().unwrap_or(s.motion_enabled);
    s.ease.compact = v["compact"].as_bool().unwrap_or(false);
    s.ease.bell = v["bell"].as_bool().unwrap_or(false);
    s.dark.pulse = v["pulse"].as_bool().unwrap_or(true);
    s.dark.fun = v["fun"].as_bool().unwrap_or(true);
    if let Some(layout) = v["layout"].as_str() {
        crate::dark::command(s, "/layout", layout);
    }
}
fn history(s: &AppState, q: &str) -> Option<String> {
    s.history
        .iter()
        .rev()
        .filter(|line| !line.starts_with('/') && line.len() <= 65536)
        .filter_map(|l| crate::palette_search::fuzzy_score(q, l).map(|score| (score, l)))
        .max_by_key(|(score, _)| *score)
        .map(|(_, l)| l.clone())
}
pub(crate) fn command(s: &mut AppState, head: &str, arg: &str, root: &Path) -> bool {
    let msg = match head {
        "/prefs" if arg == "save" => if save(s, root).is_ok() {
            "Display preferences saved"
        } else {
            "Cannot save preferences"
        }
        .into(),
        "/prefs" => {
            "/prefs save · Save layout, theme, width, density, motion, bell and mouse".into()
        }
        "/width" => match arg.parse::<u16>() {
            Ok(n @ 32..=80) => {
                s.ease.width = n;
                format!("Panel · {n} columns")
            }
            _ if arg == "auto" => {
                s.ease.width = 0;
                "Panel · automatic".into()
            }
            _ => "/width 32..80 | auto".into(),
        },
        "/density" => {
            s.ease.compact = match arg {
                "compact" => true,
                "normal" => false,
                _ => !s.ease.compact,
            };
            if s.ease.compact {
                "Compact layout"
            } else {
                "Normal layout"
            }
            .into()
        }
        "/bell" => {
            s.ease.bell = match arg {
                "on" => true,
                "off" => false,
                _ => !s.ease.bell,
            };
            if s.ease.bell {
                "Terminal bell on"
            } else {
                "Terminal bell off"
            }
            .into()
        }
        "/latest" => {
            s.scroll = 0;
            s.ease.unread = 0;
            "Following latest".into()
        }
        "/recall" => if let Some(line) = history(s, arg) {
            s.set_input(line);
            "Prompt recalled · review before sending"
        } else {
            "No matching prompt in this session"
        }
        .into(),
        "/copy-answer" => match s
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Some(Role::Assistant) && !m.text.is_empty())
        {
            Some(m) => {
                if crate::selection::copy_to_clipboard(&m.text).is_ok() {
                    "Answer copied"
                } else {
                    "Clipboard unavailable"
                }
            }
            None => "No answer to copy",
        }
        .into(),
        "/notices" => {
            if s.is_streaming() {
                "Wait for the turn to finish before opening history".into()
            } else {
                let lines = s
                    .ease
                    .notices
                    .iter()
                    .rev()
                    .take(12)
                    .map(|(at, msg)| format!("{:>4}s ago   {msg}", at.elapsed().as_secs()))
                    .collect::<Vec<_>>();
                if lines.is_empty() {
                    "No recent notices".into()
                } else {
                    s.push_system(lines.join("\n"));
                    return true;
                }
            }
        }
        _ => return false,
    };
    s.set_toast_status(msg, Duration::from_secs(4));
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restore_and_reset() {
        let mut s = AppState::default();
        s.insert_pasted("α\nβ\nγ");
        let before = s.expand_input();
        clear(&mut s);
        restore(&mut s);
        assert_eq!(s.expand_input(), before);
        clear(&mut s);
        s.ease.reset();
        restore(&mut s);
        assert!(s.input.is_empty());
    }
    #[test]
    fn preferences_do_not_persist_content() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = AppState::default();
        s.set_input("never persist this".into());
        s.ease.width = 64;
        s.ease.compact = true;
        save(&s, dir.path()).unwrap();
        let mut b = AppState::default();
        load(&mut b, dir.path());
        assert!(b.ease.compact);
        assert_eq!(b.ease.width, 64);
        assert!(!std::fs::read_to_string(dir.path().join("tui-view.json"))
            .unwrap()
            .contains("never persist"));
    }
    #[test]
    fn history_is_draft_only() {
        let mut s = AppState {
            history: vec!["inspect build".into(), "/quit".into()],
            ..Default::default()
        };
        assert!(command(&mut s, "/recall", "insb", Path::new(".")));
        assert_eq!(s.input, "inspect build");
        assert!(!s.is_streaming());
    }
}
