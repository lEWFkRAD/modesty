//! Local presentation state only. No timers own a runtime or wake a model.
use crate::{instruments, ActiveModal, AppState, StreamEvent};
use std::time::{Duration, Instant};

pub(crate) struct Dark {
    pub layout: &'static str,
    pub expanded: bool,
    pub pulse: bool,
    pub samples: instruments::Samples,
    pub sleeping: bool,
    pub dream: bool,
    pub pet: bool,
    pub waking: bool,
    pub celebrate: bool,
    pub failed: bool,
    pub fun: bool,
    pub auto_panel: bool,
    pub docked: bool,
    pub frame: u64,
    pub step: u8,
    pub effect: &'static str,
    last: Instant,
    since: Instant,
    delay: u64,
    speed: u64,
    model: String,
    palette: bool,
    side: bool,
    agents: usize,
}
impl Default for Dark {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            layout: "auto",
            expanded: false,
            pulse: true,
            samples: Default::default(),
            sleeping: false,
            dream: false,
            pet: false,
            waking: false,
            celebrate: false,
            failed: false,
            fun: true,
            auto_panel: false,
            docked: false,
            frame: 0,
            step: 8,
            effect: "startup",
            last: now,
            since: now,
            delay: 600,
            speed: 100,
            model: String::new(),
            palette: false,
            side: false,
            agents: 0,
        }
    }
}
impl Dark {
    pub fn trigger(&mut self, kind: &'static str) {
        self.effect = kind;
        self.since = Instant::now();
    }
    pub fn wake(&mut self) {
        self.last = Instant::now();
        if self.sleeping {
            self.sleeping = false;
            self.dream = false;
            self.trigger("wake");
        }
    }
    pub fn event(&mut self, ev: &StreamEvent) {
        match ev {
            StreamEvent::Error { .. } => {
                self.wake();
                self.trigger("error")
            }
            StreamEvent::Done { .. } => {
                self.wake();
                self.trigger("success")
            }
            StreamEvent::AskUser { .. }
            | StreamEvent::SubagentDone { .. }
            | StreamEvent::ToolCallPending { .. } => self.wake(),
            StreamEvent::ToolExecuted { outcome, tool, .. } => self.trigger(if !outcome.ok {
                "error"
            } else if ["edit", "write", "patch"].iter().any(|t| tool.contains(t)) {
                "code"
            } else {
                "tool"
            }),
            _ => {}
        }
    }
}
fn protected(s: &AppState) -> bool {
    s.pending().is_some()
        || s.modal.is_some()
        || !s.open_sentinels.is_empty()
        || s.audit_report.as_ref().is_some_and(|a| !a.ok)
}

pub(crate) fn route_input(s: &mut AppState, event: &crossterm::event::Event) -> bool {
    use crossterm::event::{Event, KeyCode, KeyModifiers};
    if matches!(event, Event::Resize(..)) {
        return true;
    }
    let asleep = s.dark.sleeping;
    s.dark.wake();
    if !asleep {
        return true;
    }
    match event {
        Event::Paste(_) => true,
        Event::Key(k) => match k.code {
            KeyCode::Esc => s.is_streaming(),
            KeyCode::Char('c' | 'C' | 'q' | 'Q') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                true
            }
            KeyCode::Char(_) => (k.modifiers - KeyModifiers::SHIFT).is_empty(),
            _ => false,
        },
        _ => false,
    }
}

#[test]
fn wake_forwards_cancel_and_text_but_not_blind_actions() {
    use crossterm::event::{Event, KeyCode::*, KeyEvent, KeyModifiers as Mods};
    let mut s = AppState {
        turn_active: true,
        ..Default::default()
    };
    for (code, mods, expected) in [
        (Esc, Mods::NONE, true),
        (Char('c'), Mods::CONTROL, true),
        (Char('a'), Mods::CONTROL, false),
        (Char('a'), Mods::NONE, true),
        (Enter, Mods::NONE, false),
    ] {
        s.dark.sleeping = true;
        assert_eq!(
            route_input(&mut s, &Event::Key(KeyEvent::new(code, mods))),
            expected
        );
        assert!(!s.dark.sleeping);
    }
    s.dark.sleeping = true;
    assert!(route_input(&mut s, &Event::Resize(80, 24)));
    assert!(s.dark.sleeping);
    assert!(route_input(&mut s, &Event::Paste("hi".into())));
    assert!(!s.dark.sleeping);
}
// Returns whether a short burst of animation frames is needed. Ordinary idle
// poses advance only when the existing event loop wakes for other reasons.
pub(crate) fn update(s: &mut AppState) -> bool {
    let blocked = protected(s);
    let busy = s.is_streaming() || s.artifact_rendering || s.update_in_flight;
    let palette = matches!(s.modal, Some(ActiveModal::CommandPalette(_)));
    let side = s.sidebar_visible
        || s.split_pane.visible
        || matches!(s.dark.layout, "mission" | "inspector");
    let agents = s
        .session_subagents
        .iter()
        .filter(|a| matches!(a.status.as_str(), "running" | "paused"))
        .count();
    let d = &mut s.dark;
    if blocked || agents < d.agents {
        d.wake();
    } else if busy
        || s.selection.is_some()
        || s.search.active
        || s.scroll > 0
        || !s.input.is_empty()
        || !s.pending_images.is_empty()
    {
        d.last = Instant::now();
    } else if d.delay > 0 && d.last.elapsed().as_secs() >= d.delay {
        d.sleeping = true;
    }
    d.agents = agents;
    if palette && !d.palette {
        d.trigger("palette");
    } else if side && !d.side {
        d.trigger("sidebar");
    }
    d.side = side;
    d.palette = palette;
    if s.active_model != d.model {
        if !d.model.is_empty() {
            d.trigger("model");
            d.samples = Default::default();
            s.last_tok_s = 0.;
        }
        d.model.clone_from(&s.active_model);
    }
    let age = d.since.elapsed().as_millis() as u64;
    d.frame = if s.motion_enabled {
        1 + s.started_at.elapsed().as_millis() as u64 / 100
    } else {
        0
    };
    d.step = if s.motion_enabled {
        (age / d.speed).min(8) as u8
    } else {
        8
    };
    d.pet = d.effect == "pet" && age < 2200;
    d.waking = d.effect == "wake" && age < 1000;
    d.failed = d.effect == "error" && age < 2200;
    d.celebrate = d.effect == "success" && age < 1600;
    s.motion_enabled
        && if d.sleeping {
            d.dream
        } else {
            d.step < 8 || d.pet || d.waking || d.celebrate || d.failed
        }
}

pub(crate) fn command(s: &mut AppState, head: &str, arg: &str) -> bool {
    let note = match head {
        "/layout" => {
            let layout = match arg {
                "auto" => "auto",
                "focus" => "focus",
                "dev" | "developer" => "developer",
                "mission" | "mission control" => "mission",
                "inspector" => "inspector",
                "zen" => "zen",
                _ => {
                    s.set_toast_status(
                        "/layout auto | focus | developer | mission | inspector | zen",
                        Duration::from_secs(6),
                    );
                    return true;
                }
            };
            s.dark.layout = layout;
            s.sidebar_visible = false;
            s.split_pane.visible = layout == "developer";
            if s.split_pane.visible {
                s.split_pane.tab = crate::render::split_pane::SplitTab::Diff;
            }
            s.dark.trigger("sidebar");
            format!("Layout · {layout}")
        }
        "/activity" => {
            s.dark.expanded = !s.dark.expanded;
            s.selection = None;
            s.scroll = 0;
            if s.dark.expanded {
                "Activity expanded"
            } else {
                "Activity folded"
            }
            .into()
        }
        "/pulse" => {
            s.dark.pulse = !s.dark.pulse;
            format!("Heartbeat · {}", s.dark.pulse)
        }
        "/fun" => {
            s.dark.fun = !s.dark.fun;
            format!("Mouse extras · {}", s.dark.fun)
        }
        "/pet" => {
            s.dark.trigger("pet");
            "♡ squeak!".into()
        }
        "/sleep" | "/dream" if arg.is_empty() => {
            if !protected(s) {
                s.dark.sleeping = true;
                s.dark.dream = head == "/dream";
            }
            return true;
        }
        "/sleep" => match arg {
            "off" | "0" => {
                s.dark.delay = 0;
                "Auto sleep off".into()
            }
            _ => match arg.parse::<u64>() {
                Ok(n @ 1..=1440) => {
                    s.dark.delay = n * 60;
                    format!("Display sleeps after {n} min")
                }
                _ => "/sleep [1..1440 minutes | off]".into(),
            },
        },
        "/motion" if !arg.is_empty() => {
            match arg {
                "still" | "off" | "ssh" => s.motion_enabled = false,
                "snappy" | "big" | "cinematic" | "on" => {
                    s.motion_enabled = true;
                    s.dark.speed = match arg {
                        "snappy" => 55,
                        "cinematic" => 155,
                        _ => 100,
                    };
                    s.dark.trigger("startup");
                }
                _ => {
                    s.set_toast_status(
                        "/motion snappy | big | cinematic | still",
                        Duration::from_secs(5),
                    );
                    return true;
                }
            }
            format!("Motion · {arg}")
        }
        _ => return false,
    };
    s.set_toast_status(note, Duration::from_secs(4));
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sleep_is_display_only() {
        let mut s = AppState::default();
        s.dark.last = Instant::now() - Duration::from_secs(601);
        s.turn_active = true;
        update(&mut s);
        assert!(!s.dark.sleeping);
        command(&mut s, "/dream", "");
        assert!(s.dark.sleeping && s.turn_active);
        s.dark.wake();
        update(&mut s);
        assert!(s.dark.waking && !s.dark.sleeping && s.turn_active);
    }
    #[test]
    fn sleep_settings_and_still() {
        let mut s = AppState::default();
        command(&mut s, "/sleep", "2");
        s.dark.last = Instant::now() - Duration::from_secs(121);
        update(&mut s);
        assert!(s.dark.sleeping);
        s.dark.wake();
        command(&mut s, "/motion", "ssh");
        assert!(!update(&mut s));
        assert_eq!(s.dark.frame, 0);
        assert_eq!(s.dark.step, 8);
    }
}
