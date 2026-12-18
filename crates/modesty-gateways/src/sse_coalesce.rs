//! SSE egress coalescing for gateway text deltas.
//!
//! Architecture reference: `docs/modesty-architecture-transformation-3d.html`, chapter
//! "Stream" ("Send text in small bursts ... send the first text immediately, then group
//! adjacent text of the same kind for up to 16 ms ... flush pending text before approvals,
//! errors and completion").
//!
//! Rules implemented here:
//!
//! 1. The first text delta of a burst is forwarded with zero added latency.
//! 2. Following deltas of the same kind are merged and flushed when the 16 ms window
//!    expires, so text cannot be held back indefinitely.
//! 3. Any non-text event (approvals, tool progress, `Done`, `Error`, ...) flushes the
//!    pending text first, preserving source order.
//! 4. EOF flushes the pending text before the stream ends.
//! 5. Merging only concatenates the exact incoming `String` bytes, so the client sees
//!    the same text, in the same order, as the uncoalesced stream.

#[cfg(test)]
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[cfg(test)]
use futures_util::Stream;
use modesty_core::StreamEvent;
#[cfg(test)]
use tokio::sync::mpsc::UnboundedReceiver;

/// Coalescing window for adjacent text deltas. 16 ms is one frame at 60 Hz; the audit
/// calls it a test setting rather than a measured optimum.
pub(crate) const TEXT_DELTA_FLUSH_WINDOW: Duration = Duration::from_millis(16);

/// Which text channel a delta belongs to. Reasoning and content never merge together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextKind {
    Reasoning,
    Content,
}

impl TextKind {
    fn into_event(self, text: String) -> StreamEvent {
        match self {
            TextKind::Reasoning => StreamEvent::ReasoningDelta { text },
            TextKind::Content => StreamEvent::ContentDelta { text },
        }
    }
}

struct PendingText {
    kind: TextKind,
    text: String,
    flush_at: Instant,
}

/// Buffers adjacent text deltas behind a bounded flush deadline.
///
/// Time is supplied by the caller (`now`) so the state machine stays deterministic and
/// unit-testable without a paused Tokio clock.
pub(crate) struct SseDeltaCoalescer {
    window: Duration,
    pending: Option<PendingText>,
    /// True until the first text delta of a burst has been forwarded. A non-text event
    /// ends the burst so the next text delta is delivered immediately again.
    eager: bool,
}

impl SseDeltaCoalescer {
    pub(crate) fn new(window: Duration) -> Self {
        Self {
            window,
            pending: None,
            eager: true,
        }
    }

    /// Deadline of the pending batch, if any. The egress loop waits on this while text
    /// is buffered so the batch cannot be held longer than `window`.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|p| p.flush_at)
    }

    /// Drain the pending batch into a single merged delta event.
    pub(crate) fn flush_pending(&mut self) -> Vec<StreamEvent> {
        match self.pending.take() {
            Some(p) if !p.text.is_empty() => vec![p.kind.into_event(p.text)],
            _ => Vec::new(),
        }
    }

    /// Feed one event and return the events that are ready to be transmitted, in order.
    pub(crate) fn push(&mut self, ev: StreamEvent, now: Instant) -> Vec<StreamEvent> {
        let (kind, text) = match ev {
            StreamEvent::ReasoningDelta { text } => (TextKind::Reasoning, text),
            StreamEvent::ContentDelta { text } => (TextKind::Content, text),
            other => {
                // Non-text event: flush text first so ordering is preserved, then start
                // a new burst so the next text delta is immediate again.
                let mut out = self.flush_pending();
                self.eager = true;
                out.push(other);
                return out;
            }
        };

        if let Some(p) = self.pending.as_mut() {
            if p.kind == kind {
                p.text.push_str(&text);
                return Vec::new();
            }
        }

        let mut out = self.flush_pending();
        if self.eager {
            // First text of the burst: no added latency.
            self.eager = false;
            out.push(kind.into_event(text));
        } else {
            self.pending = Some(PendingText {
                kind,
                text,
                flush_at: now + self.window,
            });
        }
        out
    }
}

/// Serialize a stream event exactly as the SSE egress always has.
pub(crate) fn encode_stream_event(ev: &StreamEvent) -> String {
    serde_json::to_string(ev).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
struct EgressState {
    rx: UnboundedReceiver<StreamEvent>,
    sid: String,
    coalescer: SseDeltaCoalescer,
    ready: VecDeque<StreamEvent>,
    closed: bool,
}

/// Turn a `StreamEvent` receiver into SSE payloads with text-delta coalescing.
///
/// Yields serialized JSON payloads (the caller wraps them in `Event::default()
/// .event("stream")`), forwards live Build Watch drafts per emitted event, and flushes
/// pending text on control events and at EOF.
#[cfg(test)]
pub(crate) fn sse_payload_stream(
    rx: UnboundedReceiver<StreamEvent>,
    sid: String,
    window: Duration,
) -> impl Stream<Item = String> {
    futures_util::stream::unfold(
        EgressState {
            rx,
            sid,
            coalescer: SseDeltaCoalescer::new(window),
            ready: VecDeque::new(),
            closed: false,
        },
        |mut st| async move {
            loop {
                if let Some(ev) = st.ready.pop_front() {
                    crate::forward_build_watch_draft(&st.sid, &ev);
                    return Some((encode_stream_event(&ev), st));
                }

                if st.closed {
                    // EOF: flush any buffered text before ending the stream.
                    st.ready.extend(st.coalescer.flush_pending());
                    if st.ready.is_empty() {
                        return None;
                    }
                    continue;
                }

                match st.coalescer.deadline() {
                    Some(deadline) => {
                        tokio::select! {
                            biased;
                            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                                st.ready.extend(st.coalescer.flush_pending());
                            }
                            incoming = st.rx.recv() => match incoming {
                                Some(ev) => st.ready.extend(st.coalescer.push(ev, Instant::now())),
                                None => {
                                    st.closed = true;
                                    st.ready.extend(st.coalescer.flush_pending());
                                }
                            },
                        }
                    }
                    None => match st.rx.recv().await {
                        Some(ev) => st.ready.extend(st.coalescer.push(ev, Instant::now())),
                        None => {
                            st.closed = true;
                            st.ready.extend(st.coalescer.flush_pending());
                        }
                    },
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    fn content(text: &str) -> StreamEvent {
        StreamEvent::ContentDelta {
            text: text.to_string(),
        }
    }

    fn reasoning(text: &str) -> StreamEvent {
        StreamEvent::ReasoningDelta {
            text: text.to_string(),
        }
    }

    fn control() -> StreamEvent {
        StreamEvent::TodoUpdated { items: Vec::new() }
    }

    fn win() -> Duration {
        TEXT_DELTA_FLUSH_WINDOW
    }

    fn texts(events: &[StreamEvent]) -> Vec<String> {
        events
            .iter()
            .map(|ev| match ev {
                StreamEvent::ContentDelta { text } => format!("content:{text}"),
                StreamEvent::ReasoningDelta { text } => format!("reasoning:{text}"),
                other => format!("other:{other:?}"),
            })
            .collect()
    }

    #[test]
    fn first_text_delta_is_immediate() {
        let now = Instant::now();
        let mut c = SseDeltaCoalescer::new(win());
        let out = c.push(content("Hel"), now);
        assert_eq!(texts(&out), vec!["content:Hel"]);
        assert!(
            c.deadline().is_none(),
            "first delta must not wait on the window"
        );
    }

    #[test]
    fn adjacent_deltas_coalesce_into_one_frame() {
        let now = Instant::now();
        let mut c = SseDeltaCoalescer::new(win());
        assert_eq!(c.push(content("Hel"), now).len(), 1);
        assert!(c.push(content("lo"), now).is_empty());
        assert!(c
            .push(content(" wor"), now + Duration::from_millis(5))
            .is_empty());
        assert_eq!(c.deadline(), Some(now + win()));
        assert_eq!(texts(&c.flush_pending()), vec!["content:lo wor"]);
        assert!(c.deadline().is_none());
    }

    #[test]
    fn window_is_bounded_without_new_input() {
        let now = Instant::now();
        let mut c = SseDeltaCoalescer::new(win());
        let _ = c.push(content("a"), now);
        let _ = c.push(content("b"), now);
        // The batch carries a deadline exactly one window past the first buffered delta,
        // so the egress loop can flush it without waiting for more input.
        assert_eq!(c.deadline(), Some(now + win()));
        assert_eq!(texts(&c.flush_pending()), vec!["content:b"]);
    }

    #[test]
    fn control_event_flushes_text_first() {
        let now = Instant::now();
        let mut c = SseDeltaCoalescer::new(win());
        // First delta of the burst is immediate; the rest is buffered.
        assert_eq!(
            texts(&c.push(content("partial"), now)),
            vec!["content:partial"]
        );
        assert!(c.push(content(" te"), now).is_empty());
        assert!(c.push(content("xt"), now).is_empty());
        let out = c.push(control(), now);
        assert_eq!(out.len(), 2);
        assert!(matches!(out[0], StreamEvent::ContentDelta { ref text } if text == " text"));
        assert!(matches!(out[1], StreamEvent::TodoUpdated { .. }));
    }

    #[test]
    fn error_event_flushes_text_first() {
        let now = Instant::now();
        let mut c = SseDeltaCoalescer::new(win());
        assert_eq!(
            texts(&c.push(reasoning("thinking"), now)),
            vec!["reasoning:thinking"]
        );
        assert!(c.push(reasoning(" ha"), now).is_empty());
        assert!(c.push(reasoning("rd"), now).is_empty());
        let out = c.push(
            StreamEvent::Error {
                message: "boom".to_string(),
            },
            now,
        );
        assert_eq!(out.len(), 2);
        assert!(matches!(out[0], StreamEvent::ReasoningDelta { ref text } if text == " hard"));
        assert!(matches!(out[1], StreamEvent::Error { .. }));
        assert!(c.deadline().is_none());
    }

    #[test]
    fn text_after_control_event_is_immediate_again() {
        let now = Instant::now();
        let mut c = SseDeltaCoalescer::new(win());
        let _ = c.push(content("one"), now);
        let _ = c.push(control(), now);
        let out = c.push(content("two"), now);
        assert_eq!(texts(&out), vec!["content:two"]);
        assert!(c.deadline().is_none());
    }

    #[test]
    fn reasoning_and_content_never_merge() {
        let now = Instant::now();
        let mut c = SseDeltaCoalescer::new(win());
        let out1 = c.push(reasoning("r1"), now);
        let out2 = c.push(content("c1"), now);
        let out3 = c.push(reasoning("r2"), now);
        assert_eq!(texts(&out1), vec!["reasoning:r1"]);
        // Content switches kind: the (empty) reasoning buffer is flushed, content is buffered.
        assert!(out2.is_empty());
        // Reasoning switches back: buffered content is flushed, then reasoning is buffered.
        assert_eq!(texts(&out3), vec!["content:c1"]);
        assert_eq!(texts(&c.flush_pending()), vec!["reasoning:r2"]);
    }

    #[test]
    fn byte_parity_across_split_utf8() {
        let original = "日本語テキスト★ h\u{e9}llo, w\u{f6}rld \u{1F600}";
        let mut c = SseDeltaCoalescer::new(win());
        let now = Instant::now();
        // One character per delta is the worst case a token stream can produce.
        let chars: Vec<char> = original.chars().collect();
        let mut emitted = String::new();
        for (i, ch) in chars.iter().enumerate() {
            let ev = content(&ch.to_string());
            for out in c.push(ev, now + Duration::from_millis(i as u64)) {
                if let StreamEvent::ContentDelta { text } = out {
                    emitted.push_str(&text);
                }
            }
        }
        for out in c.flush_pending() {
            if let StreamEvent::ContentDelta { text } = out {
                emitted.push_str(&text);
            }
        }
        assert_eq!(emitted.as_bytes(), original.as_bytes());
        assert_eq!(emitted, original);
    }

    #[test]
    fn control_frame_bytes_are_unchanged() {
        let ev = control();
        assert_eq!(
            encode_stream_event(&ev),
            r#"{"event":"todo_updated","items":[]}"#
        );
    }

    #[tokio::test]
    async fn stream_preserves_order_and_flushes_before_control_and_eof() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let stream = sse_payload_stream(rx, "sess-test".to_string(), win());
        tx.send(content("Hel")).unwrap();
        tx.send(content("lo")).unwrap();
        tx.send(control()).unwrap();
        tx.send(content("!")).unwrap();
        tx.send(StreamEvent::Error {
            message: "boom".to_string(),
        })
        .unwrap();
        drop(tx);

        let frames: Vec<String> = stream.collect().await;
        assert_eq!(frames.len(), 5, "frames: {frames:?}");
        assert_eq!(frames[0], r#"{"event":"content_delta","text":"Hel"}"#);
        assert_eq!(frames[1], r#"{"event":"content_delta","text":"lo"}"#);
        assert_eq!(frames[2], r#"{"event":"todo_updated","items":[]}"#);
        assert_eq!(frames[3], r#"{"event":"content_delta","text":"!"}"#);
        assert_eq!(frames[4], r#"{"event":"error","message":"boom"}"#);
    }

    #[tokio::test]
    async fn stream_flushes_pending_text_at_eof() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let stream = sse_payload_stream(rx, "sess-eof".to_string(), win());
        tx.send(content("abc")).unwrap();
        tx.send(content("def")).unwrap();
        drop(tx);

        let frames: Vec<String> = stream.collect().await;
        assert_eq!(frames.len(), 2, "frames: {frames:?}");
        assert_eq!(frames[0], r#"{"event":"content_delta","text":"abc"}"#);
        assert_eq!(frames[1], r#"{"event":"content_delta","text":"def"}"#);
    }

    #[tokio::test]
    async fn stream_is_byte_identical_to_input_text() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let stream = sse_payload_stream(rx, "sess-bytes".to_string(), win());
        let pieces = [
            "Gr\u{fc}\u{df}e",
            " aus",
            " M\u{fc}nchen",
            " \u{2605}",
            " \u{1F319}",
        ];
        for p in pieces {
            tx.send(content(p)).unwrap();
        }
        tx.send(control()).unwrap();
        drop(tx);

        let frames: Vec<String> = stream.collect().await;
        let mut text = String::new();
        for f in &frames {
            let v: serde_json::Value = serde_json::from_str(f).unwrap();
            if v["event"] == "content_delta" {
                text.push_str(v["text"].as_str().unwrap());
            }
        }
        assert_eq!(text.as_bytes(), pieces.concat().as_bytes());
    }
}
