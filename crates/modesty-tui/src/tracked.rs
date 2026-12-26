//! State the transcript is drawn from, with a stamp that changes on every write.
//!
//! The transcript keeps finished lines between frames, so it has to know when a
//! message or a fold changed. Nothing here relies on callers reporting that:
//! the only way to get a mutable reference is through these types, and handing
//! one out takes a new stamp. Equal stamps therefore mean equal contents.
use crate::Message;
use std::ops::{Deref, DerefMut, Index, IndexMut, RangeTo};
use std::slice::SliceIndex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Stamps are never reused in a process, so a stamp from a previous session or
/// a removed message can never match a new one.
fn fresh_stamp() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// One value with a stamp.
pub(crate) struct Tracked<T> {
    value: T,
    stamp: u64,
}

impl<T> Tracked<T> {
    pub(crate) fn stamp(&self) -> u64 {
        self.stamp
    }
}

impl<T: Default> Default for Tracked<T> {
    fn default() -> Self {
        Self {
            value: T::default(),
            stamp: fresh_stamp(),
        }
    }
}

impl<T> Deref for Tracked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.stamp = fresh_stamp();
        &mut self.value
    }
}

/// The messages of the open session, each with its own stamp.
#[derive(Default)]
pub(crate) struct Messages {
    items: Vec<Message>,
    /// One stamp per message, in the same order.
    stamps: Vec<u64>,
}

impl Messages {
    pub(crate) fn stamps(&self) -> &[u64] {
        &self.stamps
    }

    pub(crate) fn push(&mut self, message: Message) {
        self.items.push(message);
        self.stamps.push(fresh_stamp());
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.stamps.clear();
    }

    /// Remove the oldest messages.
    pub(crate) fn drain(&mut self, range: RangeTo<usize>) {
        self.items.drain(range);
        self.stamps.drain(range);
    }

    pub(crate) fn last_mut(&mut self) -> Option<&mut Message> {
        self.iter_mut().next_back()
    }

    /// Stamps each message as it is handed out, so look for the one to change
    /// with `iter` first when only one of many is wanted.
    pub(crate) fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Message> {
        self.items
            .iter_mut()
            .zip(self.stamps.iter_mut())
            .map(|(message, stamp)| {
                *stamp = fresh_stamp();
                message
            })
    }
}

impl Deref for Messages {
    type Target = [Message];
    fn deref(&self) -> &[Message] {
        &self.items
    }
}

impl<I: SliceIndex<[Message]>> Index<I> for Messages {
    type Output = I::Output;
    fn index(&self, index: I) -> &I::Output {
        &self.items[index]
    }
}

impl IndexMut<usize> for Messages {
    fn index_mut(&mut self, index: usize) -> &mut Message {
        self.stamps[index] = fresh_stamp();
        &mut self.items[index]
    }
}

impl<'a> IntoIterator for &'a Messages {
    type Item = &'a Message;
    type IntoIter = std::slice::Iter<'a, Message>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_to_change_a_message_changes_its_stamp_only() {
        let mut m = Messages::default();
        for _ in 0..4 {
            m.push(Message::default());
        }
        let changed = |m: &mut Messages, change: &dyn Fn(&mut Messages)| -> Vec<usize> {
            let before = m.stamps().to_vec();
            change(m);
            (0..before.len())
                .filter(|&i| m.stamps()[i] != before[i])
                .collect()
        };
        assert_eq!(changed(&mut m, &|m| m[1].text.push('a')), [1]);
        assert_eq!(
            changed(&mut m, &|m| m.last_mut().unwrap().text.push('a')),
            [3]
        );
        assert_eq!(
            changed(&mut m, &|m| {
                m.iter_mut().rev().nth(1).unwrap().text.push('a')
            }),
            [2, 3]
        );
        assert!(changed(&mut m, &|m| m.push(Message::default())).is_empty());
        assert!(changed(&mut m, &|m| assert_eq!(m.iter().count(), m.len())).is_empty());

        let kept = m.stamps()[2..].to_vec();
        m.drain(..2);
        assert_eq!(m.stamps(), kept);
        m.clear();
        m.push(Message::default());
        assert!(!kept.contains(&m.stamps()[0]), "stamps are never reused");
    }

    #[test]
    fn a_tracked_value_keeps_its_stamp_until_it_is_written() {
        let mut folds = Tracked::<std::collections::HashSet<usize>>::default();
        let first = folds.stamp();
        assert!(!folds.contains(&1));
        assert_eq!(folds.stamp(), first);
        folds.insert(1);
        assert_ne!(folds.stamp(), first);
    }
}
