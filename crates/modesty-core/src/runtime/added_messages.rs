//! Messages that the user writes in a chat while a turn of it still runs.
//!
//! They join the turn instead of ending it. The next round reads them. Until then they end what
//! would keep the user waiting: a wait for subagents or a background task stops, and a command that
//! still runs goes on as a background task. An open question takes the message as its answer.

use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::{oneshot, watch};

use super::ModestyRuntime;

/// How long a tool call may go on after a message came in. Most calls end by themselves in it.
const GRACE: Duration = Duration::from_secs(2);

/// Where a message went that was sent to a chat with a running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    /// The running turn reads it at its next step.
    ToTurn,
    /// The turn had asked the user something, and this is the answer.
    AsAnswer,
    /// No turn takes messages in this chat now. Send it as a new turn.
    NoTurn,
}

pub(crate) struct AddedMessage {
    pub(crate) text: String,
    pub(crate) images: Option<Vec<String>>,
    /// Told when a round has read the message.
    pub(crate) receipt: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct State {
    open: bool,
    waiting: Vec<AddedMessage>,
}

/// The messages added to the running turn of one chat.
pub(crate) struct AddedMessages {
    state: Mutex<State>,
    arrived: watch::Sender<()>,
}

impl AddedMessages {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::default(),
            arrived: watch::Sender::new(()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A turn starts. It also gets what a turn that stopped for an approval had not read yet.
    pub(crate) fn open(&self) {
        self.state().open = true;
    }

    pub(crate) fn close(&self) {
        self.state().open = false;
    }

    /// A turn that stopped for an approval can leave messages here for the turn after it.
    pub(crate) fn has_waiting(&self) -> bool {
        !self.state().waiting.is_empty()
    }

    fn is_open(&self) -> bool {
        self.state().open
    }

    fn add(&self, message: AddedMessage) -> bool {
        let mut state = self.state();
        if state.open {
            state.waiting.push(message);
            self.arrived.send_replace(());
        }
        state.open
    }

    pub(crate) fn take(&self) -> Vec<AddedMessage> {
        std::mem::take(&mut self.state().waiting)
    }

    /// For a turn that is about to end: true when it has to go on, because a message waits. When
    /// none does, no message can join from here on, so none gets lost between two turns.
    pub(crate) fn has_more_or_close(&self) -> bool {
        let mut state = self.state();
        state.open = !state.waiting.is_empty();
        state.open
    }

    /// Ends when a message waits to be read.
    async fn waiting(&self) {
        let mut arrived = self.arrived.subscribe();
        while self.state().waiting.is_empty() {
            // The sender is a field of `self`, so it cannot be gone.
            let _ = arrived.changed().await;
        }
    }

    /// The result of `work`, or `None` when the user wrote something and it still ran a moment
    /// later. `work` can then be polled again.
    pub(crate) async fn unless_added<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let long_enough = async {
            self.waiting().await;
            tokio::time::sleep(GRACE).await;
        };
        tokio::select! {
            biased;
            result = work => Some(result),
            () = long_enough => None,
        }
    }
}

impl ModestyRuntime {
    /// Give a message of the user to the turn that runs in this chat.
    pub fn add_to_running_turn(
        &self,
        session_id: &str,
        text: &str,
        images: Option<Vec<String>>,
    ) -> Added {
        if images.is_none() && self.answer_open_question(session_id, text) {
            return Added::AsAnswer;
        }
        let message = AddedMessage {
            text: text.to_string(),
            images,
            receipt: None,
        };
        match self.hand_to_turn(session_id, message) {
            true => Added::ToTurn,
            false => Added::NoTurn,
        }
    }

    /// True while a turn runs in this chat that a message can still join.
    pub fn turn_takes_messages(&self, session_id: &str) -> bool {
        self.session_turn_control(session_id).added.is_open()
    }

    pub(crate) fn hand_to_turn(&self, session_id: &str, message: AddedMessage) -> bool {
        self.session_turn_control(session_id).added.add(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(text: &str) -> AddedMessage {
        AddedMessage {
            text: text.to_string(),
            images: None,
            receipt: None,
        }
    }

    #[test]
    fn a_message_joins_only_while_a_turn_is_open_and_is_never_lost() {
        let added = AddedMessages::new();
        assert!(!added.add(message("before")));
        added.open();
        assert!(added.add(message("one")));
        assert!(added.has_more_or_close(), "the turn has to go on");
        assert_eq!(added.take().len(), 1);
        assert!(!added.has_more_or_close());
        assert!(!added.add(message("too late")), "the caller starts a turn");
        assert!(added.take().is_empty());
    }

    #[tokio::test]
    async fn work_goes_on_until_a_message_waits() {
        let added = AddedMessages::new();
        added.open();
        let short = || tokio::time::sleep(Duration::from_millis(50));
        assert_eq!(added.unless_added(short()).await, Some(()));

        assert!(added.add(message("hello")));
        assert_eq!(
            added.unless_added(short()).await,
            Some(()),
            "it ends in the grace time"
        );
        let endless = std::future::pending::<()>();
        assert_eq!(added.unless_added(endless).await, None);
    }
}
