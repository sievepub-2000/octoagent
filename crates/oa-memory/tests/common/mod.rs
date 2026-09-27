//! Fakes for the memory tests: a scripted chat model, a concept-based embedder, an in-memory
//! transcript and a settable clock.
#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicUsize, Ordering},
    },
};

use oa_memory::{
    BoxFuture, Clock, Completion, Cursor, Embedder, Memory, MemoryChat, MemoryConfig, MemoryDeps, Millis,
    Transcript, TranscriptMessage, WriteMode,
};
use parking_lot::Mutex;

pub const HOUR: Millis = 60 * 60 * 1000;
pub const DAY: Millis = 24 * HOUR;
/// 2026-03-02 00:00 UTC.
pub const T0: Millis = 1_772_409_600_000;

#[derive(Default)]
pub struct FakeClock(pub AtomicI64);

impl FakeClock {
    pub fn at(t: Millis) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(t)))
    }
    pub fn advance(&self, by: Millis) {
        self.0.fetch_add(by, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Millis {
        self.0.load(Ordering::SeqCst)
    }
}

/// Answers from a queue (or a fixed fallback) and records every call.
#[derive(Default)]
pub struct FakeChat {
    pub replies: Mutex<VecDeque<Result<Completion, String>>>,
    pub fallback: Mutex<Option<String>>,
    pub calls: Mutex<Vec<(String, String, u32)>>,
}

impl FakeChat {
    pub fn replying(replies: &[&str]) -> Arc<Self> {
        let chat = Self::default();
        for r in replies {
            chat.push(r);
        }
        Arc::new(chat)
    }
    pub fn push(&self, text: &str) {
        self.replies.lock().push_back(Ok(Completion {
            text: text.to_owned(),
            truncated: false,
        }));
    }
    pub fn push_truncated(&self) {
        self.replies.lock().push_back(Ok(Completion {
            text: String::new(),
            truncated: true,
        }));
    }
    pub fn push_error(&self) {
        self.replies.lock().push_back(Err("model unreachable".into()));
    }
    pub fn always(&self, text: &str) {
        *self.fallback.lock() = Some(text.to_owned());
    }
    pub fn calls(&self) -> Vec<(String, String, u32)> {
        self.calls.lock().clone()
    }
    pub fn call_count(&self) -> usize {
        self.calls.lock().len()
    }
}

impl MemoryChat for FakeChat {
    fn complete<'a>(
        &'a self,
        system: &'a str,
        user: &'a str,
        max_tokens: u32,
    ) -> BoxFuture<'a, Result<Completion, String>> {
        self.calls
            .lock()
            .push((system.to_owned(), user.to_owned(), max_tokens));
        let reply = self
            .replies
            .lock()
            .pop_front()
            .unwrap_or_else(|| match self.fallback.lock().clone() {
                Some(t) => Ok(Completion {
                    text: t,
                    truncated: false,
                }),
                None => Ok(Completion {
                    text: r#"{"memories":[],"topics":[]}"#.into(),
                    truncated: false,
                }),
            });
        Box::pin(async move { reply })
    }
}

/// Maps text onto concept axes, so paraphrases that share no words still land close together.
pub struct FakeEmbedder {
    pub model: String,
    pub concepts: Vec<Vec<&'static str>>,
    pub fail: std::sync::atomic::AtomicBool,
    pub calls: AtomicUsize,
    pub delay: Option<std::time::Duration>,
}

impl FakeEmbedder {
    pub fn new(concepts: Vec<Vec<&'static str>>) -> Arc<Self> {
        Arc::new(Self {
            model: "embed-1".into(),
            concepts,
            fail: Default::default(),
            calls: AtomicUsize::new(0),
            delay: None,
        })
    }
}

impl Embedder for FakeEmbedder {
    fn model_id(&self) -> &str {
        &self.model
    }
    fn embed<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<Vec<f32>, String>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let lower = text.to_lowercase();
        let mut v: Vec<f32> = self
            .concepts
            .iter()
            .map(|words| {
                if words.iter().any(|w| lower.contains(w)) {
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        v.push(0.05); // never all-zero
        let fail = self.fail.load(Ordering::SeqCst);
        let delay = self.delay;
        Box::pin(async move {
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            if fail { Err("embedder down".into()) } else { Ok(v) }
        })
    }
}

/// Conversations kept in memory; messages must be added in time order per session.
#[derive(Default)]
pub struct FakeTranscript {
    pub sessions: Mutex<Vec<(String, TranscriptMessage)>>,
    next: AtomicUsize,
}

impl FakeTranscript {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn say(&self, session: &str, at: Millis, from_user: bool, content: &str) -> String {
        let id = format!("m{:04}", self.next.fetch_add(1, Ordering::SeqCst));
        self.sessions.lock().push((
            session.to_owned(),
            TranscriptMessage {
                id: id.clone(),
                from_user,
                content: content.to_owned(),
                at,
            },
        ));
        id
    }
    pub fn user(&self, session: &str, at: Millis, content: &str) -> String {
        self.say(session, at, true, content)
    }
    pub fn assistant(&self, session: &str, at: Millis, content: &str) -> String {
        self.say(session, at, false, content)
    }
}

impl Transcript for FakeTranscript {
    fn messages_after(
        &self,
        session: &str,
        after: Option<&Cursor>,
        limit: usize,
    ) -> Result<Vec<TranscriptMessage>, String> {
        let all = self.sessions.lock();
        Ok(all
            .iter()
            .filter(|(s, _)| s == session)
            .map(|(_, m)| m.clone())
            .filter(|m| after.is_none_or(|c| (m.at, m.id.as_str()) > (c.at, c.id.as_str())))
            .take(limit)
            .collect())
    }
    fn user_messages_before(
        &self,
        session: &str,
        at: Millis,
        limit: usize,
    ) -> Result<Vec<TranscriptMessage>, String> {
        let all = self.sessions.lock();
        let before: Vec<TranscriptMessage> = all
            .iter()
            .filter(|(s, m)| s == session && m.from_user && m.at < at)
            .map(|(_, m)| m.clone())
            .collect();
        Ok(before[before.len().saturating_sub(limit)..].to_vec())
    }
}

pub struct Harness {
    pub memory: Arc<Memory>,
    pub clock: Arc<FakeClock>,
    pub chat: Arc<FakeChat>,
    pub transcript: Arc<FakeTranscript>,
}

pub fn auto_config() -> MemoryConfig {
    MemoryConfig {
        write_mode: WriteMode::Auto,
        ..MemoryConfig::default()
    }
}

pub fn harness(config: MemoryConfig) -> Harness {
    harness_with(config, None)
}

pub fn harness_with(config: MemoryConfig, embedder: Option<Arc<FakeEmbedder>>) -> Harness {
    let clock = FakeClock::at(T0);
    let chat = Arc::new(FakeChat::default());
    let transcript = FakeTranscript::new();
    let deps = MemoryDeps {
        chat: Some(chat.clone()),
        embedder: embedder.map(|e| e as Arc<dyn Embedder>),
        transcript: Some(transcript.clone()),
        clock: clock.clone(),
    };
    let memory = Arc::new(Memory::open_in_memory(config, deps).unwrap());
    Harness {
        memory,
        clock,
        chat,
        transcript,
    }
}

/// One extraction reply with the given memories and topics (JSON fragments).
pub fn reply(memories: &str, topics: &[&str]) -> String {
    let topics: Vec<String> = topics.iter().map(|t| format!("{t:?}")).collect();
    format!(r#"{{"memories":[{memories}],"topics":[{}]}}"#, topics.join(","))
}
