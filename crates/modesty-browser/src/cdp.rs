//! The line to the browser: commands out, answers and events in.
//!
//! One connection serves every tab. A tab is known by its session id.

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

const ANSWER_WITHIN: Duration = Duration::from_secs(12);

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub(crate) struct Event {
    pub method: String,
    pub params: Value,
    pub session: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Cdp {
    out: mpsc::UnboundedSender<Message>,
    waiting: Waiting,
    next_id: Arc<AtomicU64>,
    gone: Arc<AtomicBool>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Cdp {
    pub async fn connect(url: &str) -> Result<(Self, mpsc::UnboundedReceiver<Event>)> {
        let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(64 << 20))
            .max_frame_size(Some(64 << 20));
        let (socket, _) = tokio::time::timeout(
            Duration::from_secs(5),
            tokio_tungstenite::connect_async_with_config(url, Some(config), false),
        )
        .await
        .context("the browser did not answer")?
        .context("the browser did not take the connection")?;
        let (mut sink, mut stream) = socket.split();
        let (out, mut to_send) = mpsc::unbounded_channel::<Message>();
        let (events_in, events) = mpsc::unbounded_channel();
        let cdp = Self {
            out,
            waiting: Waiting::default(),
            next_id: Arc::new(AtomicU64::new(1)),
            gone: Arc::new(AtomicBool::new(false)),
        };
        tokio::spawn(async move {
            while let Some(msg) = to_send.recv().await {
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
        });
        let (waiting, gone) = (cdp.waiting.clone(), cdp.gone.clone());
        tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let Message::Text(text) = msg else { continue };
                let Ok(mut v) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = v["id"].as_u64() {
                    if let Some(tx) = lock(&waiting).remove(&id) {
                        let _ = tx.send(match v.get("error") {
                            Some(e) => Err(e["message"].as_str().unwrap_or("refused").to_string()),
                            None => Ok(v["result"].take()),
                        });
                    }
                } else if let Some(method) = v["method"].as_str().map(str::to_string) {
                    let _ = events_in.send(Event {
                        method,
                        session: v["sessionId"].as_str().map(str::to_string),
                        params: v["params"].take(),
                    });
                }
            }
            gone.store(true, Ordering::Relaxed);
            lock(&waiting).clear();
        });
        Ok((cdp, events))
    }

    /// The window was closed, or the browser ended.
    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    pub async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.waiting).insert(id, tx);
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let closed = || anyhow!("the browser window was closed");
        if self.is_gone() || self.out.send(Message::text(msg.to_string())).is_err() {
            lock(&self.waiting).remove(&id);
            return Err(closed());
        }
        match tokio::time::timeout(ANSWER_WITHIN, rx).await {
            Ok(Ok(answer)) => answer.map_err(|e| anyhow!("{method}: {e}")),
            Ok(Err(_)) => Err(closed()),
            Err(_) => {
                lock(&self.waiting).remove(&id);
                Err(anyhow!("the page did not answer in time ({method})"))
            }
        }
    }
}
