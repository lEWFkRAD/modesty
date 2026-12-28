use crate::{clipboard_img::PendingImageAttachment, state::AppState};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

type Followup = (
    String,
    String,
    Vec<PendingImageAttachment>,
    bool,
    Option<String>,
);
#[derive(Default)]
pub(crate) struct Flow {
    queue: VecDeque<Followup>,
    pub(crate) sender: Option<mpsc::Sender<(String, oneshot::Sender<()>)>>,
    receipts: Vec<(String, oneshot::Receiver<()>)>,
    pub(crate) rotate: bool,
    quit: Option<Instant>,
}
impl AppState {
    pub(crate) fn stop_flow(&mut self) {
        self.flow.sender = None;
        self.flow.rotate = true;
        self.flow.quit = None;
        for item in &mut self.flow.queue {
            item.3 = true;
        }
        if !self.flow.queue.is_empty() {
            self.push_system(
                "Queue paused. Ctrl+K restores the next follow-up in its original session.",
            );
        }
        self.poll_steers(true);
    }
    pub(crate) fn queue_followup(&mut self, text: &str) {
        let Some(sid) = self.session_id.clone() else {
            self.set_input(text.into());
            return;
        };
        self.flow.queue.push_back((
            sid,
            text.into(),
            std::mem::take(&mut self.pending_images),
            false,
            self.active_scope.as_ref().map(|s| s.name.clone()),
        ));

        self.push_system(format!(
            "Queued follow-up #{} · Ctrl+K recall · Ctrl+D steer text",
            self.flow.queue.len()
        ));
    }
    pub(crate) fn next_followup(
        &mut self,
        recall: bool,
    ) -> Option<(String, Vec<PendingImageAttachment>)> {
        if !recall && (self.is_streaming() || self.pending().is_some() || self.modal.is_some()) {
            return None;
        }
        let sid = self.session_id.as_ref()?;
        let i = self
            .flow
            .queue
            .iter()
            .position(|(id, _, _, paused, scope)| {
                id == sid
                    && scope.as_ref() == self.active_scope.as_ref().map(|s| &s.name)
                    && (recall || !paused)
            })?;
        let (_, text, imgs, _, _) = self.flow.queue.remove(i)?;
        Some((text, imgs))
    }
    /// True when `recall_followup` has a queued message for this session and scope.
    pub(crate) fn has_queued_followup(&self) -> bool {
        let scope = self.active_scope.as_ref().map(|s| &s.name);
        self.flow
            .queue
            .iter()
            .any(|(id, _, _, _, s)| Some(id) == self.session_id.as_ref() && s.as_ref() == scope)
    }
    pub(crate) fn recall_followup(&mut self) {
        if !self.input.is_empty() || !self.pending_images.is_empty() {
            self.push_system("Clear draft before recalling a follow-up");
            return;
        }
        if let Some((text, imgs)) = self.next_followup(true) {
            self.set_input(text);
            self.pending_images = imgs;
        } else {
            self.push_system("No queued follow-up here");
        }
    }
    pub(crate) fn steer(&mut self, display: String) {
        let text = self.expand_input().trim().to_owned();
        let (tx, rx) = oneshot::channel();
        if text.is_empty()
            || !self.pending_images.is_empty()
            || !self
                .flow
                .sender
                .as_ref()
                .is_some_and(|s| s.try_send((text, tx)).is_ok())
        {
            self.push_system(
                "Not steered · needs text only and an active main turn · Enter sends a follow-up",
            );
            return;
        }
        self.flow.receipts.push((display, rx));
        self.clear_input();
        self.push_system("Steering pending next round · never resent as a follow-up");
    }
    pub(crate) fn poll_steers(&mut self, stop: bool) {
        for (text, mut rx) in std::mem::take(&mut self.flow.receipts) {
            match rx.try_recv() {
                // The turn shows the message itself when it reads it.
                Ok(()) => {}
                Err(oneshot::error::TryRecvError::Empty) if !stop => {
                    self.flow.receipts.push((text, rx))
                }
                _ => self.push_system(format!("Steering unconfirmed · not retried: {text}")),
            }
        }
    }
    pub(crate) fn queued_followup_count(&self) -> usize {
        self.flow.queue.len()
    }
    pub(crate) fn disarm_quit(&mut self) {
        self.flow.quit = None;
    }
    pub(crate) fn confirm_quit(&mut self) -> bool {
        if self
            .flow
            .quit
            .take()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(4))
        {
            return true;
        }
        if !self.is_streaming()
            && self.pending().is_none()
            && self.input.is_empty()
            && self.pending_images.is_empty()
            && self.flow.queue.is_empty()
            && self.modal.is_none()
        {
            return true;
        }
        self.flow.quit = Some(Instant::now());
        self.set_toast_status(
            "Ctrl+Q again to quit and discard work",
            Duration::from_secs(4),
        );
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paused_queue_is_session_bound() {
        let mut a = AppState {
            session_id: Some("a".into()),
            ..Default::default()
        };
        a.queue_followup("one");
        a.queue_followup("two");
        a.turn_active = true;
        assert!(a.next_followup(false).is_none());
        a.reset_turn_state_for_session_change();
        a.session_id = Some("b".into());
        assert!(a.next_followup(true).is_none());
        a.session_id = Some("a".into());
        assert!(a.next_followup(false).is_none());
        assert_eq!(a.next_followup(true).unwrap().0, "one");
        assert_eq!(a.next_followup(true).unwrap().0, "two");
        assert!(a.next_followup(true).is_none());
    }
    #[test]
    fn closed_steer_never_replays() {
        let mut a = AppState::default();
        let (tx, rx) = mpsc::channel(1);
        a.flow.sender = Some(tx);
        a.set_input("change".into());
        a.steer("change".into());
        drop(rx);
        a.poll_steers(false);
        assert!(a.flow.receipts.is_empty() && a.flow.queue.is_empty());
        a.set_input("late".into());
        a.steer("late".into());
        assert_eq!(a.input, "late");
        assert!(!a.confirm_quit());
        a.disarm_quit();
        assert!(!a.confirm_quit());
        assert!(a.confirm_quit());
    }
}
