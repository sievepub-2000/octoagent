//! A minimal DevTools protocol client: one WebSocket to the browser, commands matched to
//! replies by id, page commands routed with a flat `sessionId`. Events (messages without an id)
//! go to one receiver, taken with [`Cdp::take_events`]; [`Notifier`] answers them without waiting.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::BrowserError;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub(crate) struct Cdp {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next: Arc<AtomicU64>,
    events: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// Sends commands whose replies nobody waits for (answers to events), from any task.
#[derive(Clone)]
pub(crate) struct Notifier {
    out: mpsc::UnboundedSender<Message>,
    next: Arc<AtomicU64>,
}

impl Notifier {
    pub(crate) fn send(&self, method: &str, params: Value, session: Option<&str>) {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let _ = self.out.send(Message::Text(msg.to_string().into()));
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Cdp {
    pub(crate) async fn connect(url: &str) -> Result<Cdp, BrowserError> {
        let (socket, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| BrowserError::Protocol(format!("connecting to the browser: {e}")))?;
        let (mut sink, mut stream) = socket.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::default();
        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
        });
        let replies = Arc::clone(&pending);
        let (events_tx, events_rx) = mpsc::unbounded_channel::<Value>();
        let reader = tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let Message::Text(text) = msg else { continue };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let Some(id) = value.get("id").and_then(Value::as_u64) else {
                    if value.get("method").is_some() {
                        let _ = events_tx.send(value);
                    }
                    continue;
                };
                let Some(tx) = replies.lock().remove(&id) else {
                    continue;
                };
                let reply = match value.get("error") {
                    Some(err) => Err(err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("error")
                        .to_owned()),
                    None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = tx.send(reply);
            }
            // The browser went away: fail whatever still waits.
            replies.lock().clear();
        });
        Ok(Cdp {
            out,
            pending,
            next: Arc::new(AtomicU64::new(1)),
            events: Mutex::new(Some(events_rx)),
            tasks: vec![writer, reader],
        })
    }

    /// The browser's events, once; the channel closes when the connection does.
    pub(crate) fn take_events(&self) -> Option<mpsc::UnboundedReceiver<Value>> {
        self.events.lock().take()
    }

    pub(crate) fn notifier(&self) -> Notifier {
        Notifier {
            out: self.out.clone(),
            next: Arc::clone(&self.next),
        }
    }

    /// Sends `method` (to the page `session` when given) and waits for its result.
    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);
        self.out
            .send(Message::Text(msg.to_string().into()))
            .map_err(|_| BrowserError::Protocol("the browser connection is closed".into()))?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(BrowserError::Page(format!("{method}: {e}"))),
            Ok(Err(_)) => Err(BrowserError::Protocol("the browser connection closed".into())),
            Err(_) => {
                self.pending.lock().remove(&id);
                Err(BrowserError::Timeout(format!(
                    "{method} took longer than {}s",
                    timeout.as_secs()
                )))
            }
        }
    }
}
