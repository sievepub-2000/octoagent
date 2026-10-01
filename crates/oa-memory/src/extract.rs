//! Background distillation: read each session's new messages past its cursor, cut them into
//! segments at long silences, ask the model for add / update / delete decisions, apply them
//! through the write path, and count the subjects the user asked about.

use std::{fmt::Write as _, sync::Arc, time::Duration};

use parking_lot::Mutex;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::{
    Memory, MemoryError,
    memory::WriteSource,
    model::{MemoryDraft, MemoryItem, MemoryKind, MemoryOrigin, Millis, Tombstone, TopicStat},
    prompts,
    store_aux::{Cursor, PendingSession, meta},
    text,
};

const MAX_MESSAGES_PER_RUN: usize = 40;
const MAX_ITEMS_PER_SEGMENT: usize = 8;
/// Messages an hour apart are almost never about the same thing.
const SEGMENT_GAP: Millis = 60 * 60 * 1000;
const MAX_SEGMENTS_PER_RUN: usize = 3;
/// Earlier user messages shown as read-only context ("就用前面那个吧").
const CONTEXT_LINES: usize = 4;
const MAX_LINE_CHARS: usize = 1000;
const MAX_PENDING_SESSIONS: usize = 32;
/// Stored memories shown to the model: a small relevant set, not the whole store.
pub(crate) const RELEVANT_CANDIDATES: usize = 15;
pub(crate) const SHOWN_TOPICS: usize = 12;
const SHOWN_TOMBSTONES: usize = 30;
pub(crate) const TOPIC_CANDIDATES: usize = 40;
const BUDGET_TOKENS: u32 = 1200;
const RETRY_BUDGET_TOKENS: u32 = 4000;
const FOLLOW_UP: Millis = 15_000;

/// Scheduler bookkeeping: when the next run is due, and a wake-up signal.
#[derive(Default)]
pub(crate) struct SchedulerState {
    pub(crate) wake: tokio::sync::Notify,
    pub(crate) due: Mutex<Option<Millis>>,
}

/// One user message, with the identity of the message it came from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Line {
    pub(crate) session: String,
    pub(crate) message: String,
    pub(crate) at: Millis,
    pub(crate) content: String,
}

/// One coherent stretch of a session handed to the model as a unit.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Segment {
    pub(crate) lines: Vec<Line>,
    /// Earlier user messages (behind the cursor): shown, never extracted from.
    pub(crate) context: Vec<String>,
    /// Newest message the segment covers (assistant replies included); the cursor moves here.
    pub(crate) end: Cursor,
}

/// One instruction from the extraction model.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Decision {
    pub(crate) action: String,
    pub(crate) kind: String,
    /// Index of an existing note (update / delete).
    pub(crate) target: Option<i64>,
    pub(crate) topic: String,
    pub(crate) content: String,
    pub(crate) importance: i64,
    /// 1-based line the statement came from.
    pub(crate) source: Option<i64>,
    pub(crate) expires_at: Option<String>,
    pub(crate) inferred: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Response {
    pub(crate) memories: Vec<Decision>,
    pub(crate) topics: Vec<String>,
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ExtractionReport {
    pub segments: usize,
    pub stored: usize,
    /// Nothing ran because no chat model is configured; cursors did not move.
    pub no_model: bool,
    /// More work is queued for a follow-up run.
    pub more: bool,
}

#[derive(Debug)]
pub(crate) enum SegmentError {
    /// The model's output was unusable; retried a bounded number of times, then skipped.
    Invalid(String),
    /// The model could not be reached; the range stays unread.
    Model(String),
    Store(MemoryError),
}

impl From<MemoryError> for SegmentError {
    fn from(e: MemoryError) -> Self {
        Self::Store(e)
    }
}

/// Tolerates fenced code blocks and prose around the JSON object.
pub(crate) fn parse_response(content: &str) -> Result<Response, String> {
    let mut trimmed = content.trim();
    if trimmed.is_empty() {
        return Ok(Response::default());
    }
    if let Some(fence) = trimmed.find("```") {
        let mut rest = &trimmed[fence + 3..];
        if let Some(newline) = rest.find('\n') {
            rest = &rest[newline + 1..];
        }
        if let Some(end) = rest.find("```") {
            rest = &rest[..end];
        }
        trimmed = rest.trim();
    }
    let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) else {
        return Err("no JSON object in response".into());
    };
    if end <= start {
        return Err("no JSON object in response".into());
    }
    serde_json::from_str(&trimmed[start..=end]).map_err(|e| e.to_string())
}

/// `YYYY-MM-DD` or RFC 3339, and only a future instant; anything else is dropped.
pub(crate) fn parse_expiry(value: Option<&str>, now: Millis) -> Option<Millis> {
    let value = value?.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("null") {
        return None;
    }
    let format = time::macros::format_description!("[year]-[month]-[day]");
    let at = time::Date::parse(value, &format)
        .map(|d| d.midnight().assume_utc())
        .or_else(|_| time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339))
        .ok()?;
    let millis = i64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()?;
    (millis > now).then_some(millis)
}

fn date_time(at: Millis) -> String {
    let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]");
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(at) * 1_000_000)
        .ok()
        .and_then(|t| t.format(&format).ok())
        .unwrap_or_default()
}

/// The user side of one extraction call.
pub(crate) fn build_prompt(
    segment: &Segment,
    existing: &[MemoryItem],
    forgotten: &[Tombstone],
    topics: &[TopicStat],
    instructions: &str,
) -> String {
    let mut b = String::new();
    if !segment.context.is_empty() {
        b.push_str("Earlier in this conversation (context only, do not record from these):\n");
        for line in &segment.context {
            let _ = writeln!(b, "- {line}");
        }
        b.push('\n');
    }
    b.push_str("Existing notes:\n");
    if existing.is_empty() {
        b.push_str("(none)\n");
    }
    for (index, item) in existing.iter().enumerate() {
        let _ = writeln!(
            b,
            "[{index}] [{}] (topic: {}) {}",
            item.kind.as_str(),
            item.topic,
            item.content
        );
    }
    let forgotten: Vec<&str> = forgotten
        .iter()
        .map(|t| t.topic.as_str())
        .filter(|t| !t.is_empty())
        .collect();
    if !forgotten.is_empty() {
        b.push_str(
            "\nThe user deleted notes about these topics. Do not re-add them unless this transcript says \
             something genuinely new about them:\n",
        );
        for topic in forgotten {
            let _ = writeln!(b, "- {topic}");
        }
    }
    let shown: Vec<&str> = topics
        .iter()
        .map(|t| t.topic.as_str())
        .filter(|t| !t.is_empty())
        .take(SHOWN_TOPICS)
        .collect();
    if !shown.is_empty() {
        b.push_str("\nSubjects already tracked for this user:\n");
        for topic in shown {
            let _ = writeln!(b, "- {topic}");
        }
        b.push_str(
            "Reuse one of these labels EXACTLY only when the transcript is about the SAME subject,\n\
             just worded differently. Being in the same domain is not enough: if\n\
             \"门店排班管理\" is tracked and the user asks how a shift swap gets approved, that\n\
             is a different subject (\"排班审批流程\") — building the roster and approving\n\
             changes to it are different things this person does.\n\
             When nothing above names the same subject, write a new label at the same level of\n\
             generality as these. Do not force a fit, and do not name the individual question.\n",
        );
    }
    if !instructions.is_empty() {
        let _ = write!(
            b,
            "\nWorkspace rules (follow these in addition to the above):\n<rules>\n{instructions}\n</rules>\n"
        );
    }
    b.push_str("\nWhat the user said:\n<transcript>\n");
    for (index, line) in segment.lines.iter().enumerate() {
        let _ = writeln!(b, "[{}] ({}) {}", index + 1, date_time(line.at), line.content);
    }
    b.push_str("</transcript>\n");
    b
}

fn clip(s: &str) -> String {
    s.trim().chars().take(MAX_LINE_CHARS).collect()
}

fn tail(lines: &[String], n: usize) -> Vec<String> {
    lines[lines.len().saturating_sub(n)..].to_vec()
}

impl Memory {
    /// Records that a session has a finished turn to distil and wakes the scheduler. Cheap;
    /// call it after every turn. Does nothing unless memory is on in `auto` write mode.
    pub fn schedule_extraction(&self, session_id: &str) {
        let config = self.config();
        if !config.auto_extract() || !self.enabled() || session_id.trim().is_empty() {
            return;
        }
        let now = self.now();
        let last = {
            let db = self.db();
            if let Err(e) = db.enqueue_session(session_id, now) {
                tracing::warn!(error = %e, "memory: record pending session failed");
                return;
            }
            db.meta(meta::LAST_EXTRACTED_AT).ok().flatten()
        };
        let delay = i64::try_from(config.extract_delay.as_millis()).unwrap_or(i64::MAX);
        let floor = last.map_or(0, |l| {
            l + i64::try_from(config.extract_min_interval.as_millis()).unwrap_or(0)
        });
        let due = (now + delay).max(floor);
        // A run already coming will drain this session too.
        self.scheduler.due.lock().get_or_insert(due);
        self.scheduler.wake.notify_one();
    }

    /// Runs the scheduler until `cancel`: waits for a due run, then distils pending sessions.
    pub async fn run_scheduler(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            let due = *self.scheduler.due.lock();
            let wait = due.map(|d| d - self.now());
            match wait {
                Some(w) if w <= 0 => {
                    *self.scheduler.due.lock() = None;
                    if let Err(e) = self.run_extraction().await {
                        tracing::warn!(error = %e, "memory: extraction run failed");
                    }
                    continue;
                }
                Some(w) => {
                    let sleep = Duration::from_millis(u64::try_from(w).unwrap_or(0));
                    tokio::select! {
                        () = cancel.cancelled() => return,
                        () = self.scheduler.wake.notified() => {}
                        () = tokio::time::sleep(sleep) => {}
                    }
                }
                None => {
                    tokio::select! {
                        () = cancel.cancelled() => return,
                        () = self.scheduler.wake.notified() => {}
                    }
                }
            }
        }
    }

    /// One distillation pass over pending sessions, now. The scheduler calls this; tests and
    /// a "distil now" button may too.
    ///
    /// # Errors
    /// [`MemoryError::Store`]; model problems leave messages unread and are not errors.
    pub async fn run_extraction(&self) -> Result<ExtractionReport, MemoryError> {
        let _running = self.extraction.lock().await;
        let mut report = ExtractionReport::default();
        if !self.config().auto_extract() || !self.enabled() {
            return Ok(report);
        }
        if self.deps.chat.is_none() {
            report.no_model = true;
            return Ok(report);
        }
        self.db().expire_overdue(self.now())?;
        let sessions = self.db().pending_sessions(MAX_PENDING_SESSIONS)?;
        'sessions: for session in sessions {
            let (segments, more) = match self.collect_segments(&session) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(session = %session.session_id, error = %e, "memory: read transcript failed");
                    continue;
                }
            };
            if segments.is_empty() {
                self.db().set_session_done(&session.session_id, self.now())?;
                continue;
            }
            let last = segments.len() - 1;
            for (i, segment) in segments.into_iter().enumerate() {
                if !segment.lines.is_empty() {
                    match self.extract_segment(&segment).await {
                        Ok(stored) => report.stored += stored,
                        Err(SegmentError::Invalid(e)) => {
                            let skip = self.db().record_failure(&session.session_id, self.now())?;
                            tracing::warn!(session = %session.session_id, error = %e, skip, "memory: unusable extraction output");
                            if !skip {
                                report.segments += 1;
                                continue 'sessions;
                            }
                        }
                        Err(SegmentError::Model(e)) => {
                            tracing::warn!(error = %e, "memory: extraction model unavailable; messages stay unread");
                            break 'sessions;
                        }
                        Err(SegmentError::Store(e)) => return Err(e),
                    }
                }
                self.db()
                    .checkpoint(&session.session_id, &segment.end, !more && i == last, self.now())?;
                report.segments += 1;
                if report.segments >= MAX_SEGMENTS_PER_RUN {
                    break 'sessions;
                }
            }
        }
        let now = self.now();
        self.db().set_meta(meta::LAST_EXTRACTED_AT, now)?;
        report.more = self.db().has_pending_sessions()?;
        if report.more {
            self.scheduler.due.lock().get_or_insert(now + FOLLOW_UP);
            self.scheduler.wake.notify_one();
        }
        self.consolidate_if_due().await;
        Ok(report)
    }

    /// A bounded page of the session past its cursor, cut into segments.
    fn collect_segments(&self, session: &PendingSession) -> Result<(Vec<Segment>, bool), String> {
        let Some(transcript) = self.deps.transcript.clone() else {
            return Ok((Vec::new(), false));
        };
        let mut messages = transcript.messages_after(
            &session.session_id,
            session.cursor.as_ref(),
            MAX_MESSAGES_PER_RUN + 1,
        )?;
        let more = messages.len() > MAX_MESSAGES_PER_RUN;
        messages.truncate(MAX_MESSAGES_PER_RUN);
        let mut segments: Vec<Segment> = Vec::new();
        let mut current = Segment::default();
        let mut has_rows = false;
        let mut last_user_at: Option<Millis> = None;
        for message in messages {
            let content = message.content.trim().to_owned();
            let is_user = message.from_user && !content.is_empty();
            if is_user && last_user_at.is_some_and(|at| message.at - at > SEGMENT_GAP) && has_rows {
                segments.push(std::mem::take(&mut current));
            }
            current.end = Cursor {
                at: message.at,
                id: message.id.clone(),
            };
            has_rows = true;
            if !is_user {
                continue;
            }
            last_user_at = Some(message.at);
            current.lines.push(Line {
                session: session.session_id.clone(),
                message: message.id,
                at: message.at,
                content: clip(&content),
            });
        }
        if has_rows {
            segments.push(current);
        }
        for i in 0..segments.len() {
            let Some(first) = segments[i].lines.first() else {
                continue;
            };
            segments[i].context = if i == 0 {
                transcript
                    .user_messages_before(&session.session_id, first.at, CONTEXT_LINES * 4)
                    .map(|before| {
                        let lines: Vec<String> = before
                            .iter()
                            .map(|m| clip(&m.content))
                            .filter(|c| !c.is_empty())
                            .collect();
                        tail(&lines, CONTEXT_LINES)
                    })
                    .unwrap_or_default()
            } else {
                let previous: Vec<String> = segments[i - 1].lines.iter().map(|l| l.content.clone()).collect();
                tail(&previous, CONTEXT_LINES)
            };
        }
        Ok((segments, more))
    }

    /// The stored memories this segment could be about: everything when the store is small,
    /// else the closest by vector (or the most important, without an embedder).
    async fn relevant_existing(&self, segment: &Segment) -> Result<Vec<MemoryItem>, MemoryError> {
        let existing =
            self.db()
                .list_active_by_kinds(&MemoryKind::ALL, RELEVANT_CANDIDATES + 1, self.now())?;
        if existing.len() <= RELEVANT_CANDIDATES {
            return Ok(existing);
        }
        let query: String = segment.lines.iter().map(|l| format!("{}\n", l.content)).collect();
        let hits = self
            .vector_search(&query, &MemoryKind::ALL, RELEVANT_CANDIDATES)
            .await;
        if hits.is_empty() {
            return Ok(existing.into_iter().take(RELEVANT_CANDIDATES).collect());
        }
        Ok(hits.into_iter().map(|(item, _)| item).collect())
    }

    async fn extract_segment(&self, segment: &Segment) -> Result<usize, SegmentError> {
        let chat = self
            .deps
            .chat
            .clone()
            .ok_or_else(|| SegmentError::Model("no chat model".into()))?;
        let existing = self.relevant_existing(segment).await?;
        let (forgotten, topics) = {
            let db = self.db();
            (db.tombstones(SHOWN_TOMBSTONES)?, db.top_topics(TOPIC_CANDIDATES)?)
        };
        let prompt = build_prompt(
            segment,
            &existing,
            &forgotten,
            &topics,
            &self.config().extract_instructions,
        );
        let mut completion = chat
            .complete(&oa_core::prompts::text(&prompts::EXTRACTION_SYSTEM), &prompt, BUDGET_TOKENS)
            .await
            .map_err(SegmentError::Model)?;
        if completion.truncated {
            // Reasoning models that ignore the "no thinking" flag need room before they answer.
            completion = chat
                .complete(&oa_core::prompts::text(&prompts::EXTRACTION_SYSTEM), &prompt, RETRY_BUDGET_TOKENS)
                .await
                .map_err(SegmentError::Model)?;
            if completion.truncated {
                return Err(SegmentError::Invalid(format!(
                    "no usable output within {RETRY_BUDGET_TOKENS} tokens"
                )));
            }
        }
        let parsed = parse_response(&completion.text).map_err(SegmentError::Invalid)?;
        let written = self.apply_decisions(segment, &existing, parsed.memories)?;
        for item in &written {
            self.store_embedding(item).await;
        }
        self.observe_topics(&parsed.topics).await;
        Ok(written.len())
    }

    /// Turns model decisions into stored state; one bad entry never discards the rest.
    pub(crate) fn apply_decisions(
        &self,
        segment: &Segment,
        existing: &[MemoryItem],
        decisions: Vec<Decision>,
    ) -> Result<Vec<MemoryItem>, MemoryError> {
        let now = self.now();
        let mut written = Vec::new();
        let mut applied = 0;
        let mut seen_keys = std::collections::HashSet::new();
        for decision in decisions {
            if applied >= MAX_ITEMS_PER_SEGMENT {
                break;
            }
            let action = decision.action.trim().to_ascii_lowercase();
            if !matches!(action.as_str(), "add" | "update" | "delete") {
                continue;
            }
            let mut topic = text::sanitize_topic(&decision.topic);
            let mut target: Option<MemoryItem> = None;
            if action != "add" {
                target = match decision.target {
                    Some(i) => match usize::try_from(i).ok().and_then(|i| existing.get(i)) {
                        Some(t) => Some(t.clone()),
                        None => continue,
                    },
                    None => self
                        .db()
                        .find_live_by_key(&text::memory_key(&topic, &decision.content))?,
                };
                let Some(t) = &target else { continue };
                topic.clone_from(&t.topic);
            }
            let key = text::memory_key(&topic, &decision.content);
            if !key.is_empty() && seen_keys.contains(&key) {
                continue;
            }
            if action == "delete" {
                if let Some(t) = &target {
                    self.db().supersede(&t.id, "", now)?;
                    seen_keys.insert(key);
                    applied += 1;
                }
                continue;
            }
            if text::sanitize_content(&decision.content).is_empty() {
                continue;
            }
            let line = decision
                .source
                .and_then(|s| usize::try_from(s).ok())
                .filter(|s| (1..=segment.lines.len()).contains(s))
                .and_then(|s| segment.lines.get(s - 1))
                .or_else(|| segment.lines.first());
            let draft = MemoryDraft {
                kind: MemoryKind::parse(&decision.kind),
                content: decision.content.clone(),
                topic,
                importance: text::clamp_importance(if decision.importance == 0 {
                    3
                } else {
                    decision.importance
                }),
                origin: MemoryOrigin::Extracted,
                inferred: decision.inferred,
                expires_at: parse_expiry(decision.expires_at.as_deref(), now),
                source_session: line.map(|l| l.session.clone()).unwrap_or_default(),
                source_message: line.map(|l| l.message.clone()).unwrap_or_default(),
            };
            let target_id = target
                .as_ref()
                .filter(|_| action == "update")
                .map(|t| t.id.clone())
                .unwrap_or_default();
            match self.write(draft, &target_id, WriteSource::Extraction) {
                Ok(item) => {
                    seen_keys.insert(key);
                    applied += 1;
                    written.push(item);
                }
                Err(
                    MemoryError::PreviouslyForgotten
                    | MemoryError::Sensitive
                    | MemoryError::Conflict
                    | MemoryError::Empty,
                ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(written)
    }
}
