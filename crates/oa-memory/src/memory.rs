//! The [`Memory`] service: construction, settings and the single write path.

use std::{path::Path, sync::Arc, time::Duration};

use parking_lot::{Mutex, MutexGuard, RwLock};

use crate::{
    MemoryError,
    llm::{Clock, Embedder, MemoryChat, SystemClock, Transcript},
    model::{
        MemoryConfig, MemoryDraft, MemoryItem, MemoryKind, MemoryOrigin, MemorySettings, MemoryStatus,
        Millis, TopicStat, limits,
    },
    store::Store,
    store_aux::meta,
    text,
};

/// How long a rejected message keeps blocking re-derivation from that same message.
const REJECTED_MESSAGE_WINDOW: Millis = 60 * 60 * 1000;

/// Everything memory needs from outside. All optional except the clock: without a chat model
/// nothing is extracted, without an embedder recall is lexical, without a transcript
/// extraction has nothing to read.
#[derive(Clone)]
pub struct MemoryDeps {
    pub chat: Option<Arc<dyn MemoryChat>>,
    pub embedder: Option<Arc<dyn Embedder>>,
    pub transcript: Option<Arc<dyn Transcript>>,
    pub clock: Arc<dyn Clock>,
}

impl Default for MemoryDeps {
    fn default() -> Self {
        Self {
            chat: None,
            embedder: None,
            transcript: None,
            clock: Arc::new(SystemClock),
        }
    }
}

/// Where a write comes from; decides whether it takes effect or waits for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteSource {
    /// `remember`, the manager, a promoted topic the user asked for.
    User,
    /// Background distillation or topic promotion.
    Extraction,
    /// A consolidation merge of statements that are already in effect.
    Consolidation,
}

/// Long-term memory for one user.
pub struct Memory {
    pub(crate) store: Mutex<Store>,
    config: RwLock<MemoryConfig>,
    pub(crate) deps: MemoryDeps,
    /// Serialises extraction runs.
    pub(crate) extraction: tokio::sync::Mutex<()>,
    /// One reflection at a time (see `learn`).
    pub(crate) reflection: tokio::sync::Mutex<()>,
    pub(crate) scheduler: crate::extract::SchedulerState,
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memory")
            .field("config", &*self.config.read())
            .finish_non_exhaustive()
    }
}

impl Memory {
    /// Opens (creating if needed) the store at `path`.
    ///
    /// # Errors
    /// [`MemoryError::Store`] when the file cannot be opened or migrated.
    pub fn open(path: &Path, config: MemoryConfig, deps: MemoryDeps) -> Result<Self, MemoryError> {
        Ok(Self::with_store(Store::open(path)?, config, deps))
    }

    /// A store that lives only as long as this value (tests, previews).
    ///
    /// # Errors
    /// [`MemoryError::Store`] if SQLite cannot start.
    pub fn open_in_memory(config: MemoryConfig, deps: MemoryDeps) -> Result<Self, MemoryError> {
        Ok(Self::with_store(Store::open_in_memory()?, config, deps))
    }

    fn with_store(store: Store, config: MemoryConfig, deps: MemoryDeps) -> Self {
        Self {
            store: Mutex::new(store),
            config: RwLock::new(config.normalized()),
            deps,
            extraction: tokio::sync::Mutex::new(()),
            reflection: tokio::sync::Mutex::new(()),
            scheduler: crate::extract::SchedulerState::default(),
        }
    }

    pub(crate) fn db(&self) -> MutexGuard<'_, Store> {
        self.store.lock()
    }

    pub(crate) fn now(&self) -> Millis {
        self.deps.clock.now()
    }

    #[must_use]
    pub fn config(&self) -> MemoryConfig {
        self.config.read().clone()
    }

    pub fn set_config(&self, config: MemoryConfig) {
        *self.config.write() = config.normalized();
        self.scheduler.wake.notify_one();
    }

    /// Memory is on: the setting and the user's own switch.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.config.read().enabled && self.db().meta(meta::USER_ENABLED).ok().flatten() != Some(0)
    }

    /// The user's own switch, independent of the setting.
    ///
    /// # Errors
    /// [`MemoryError::Store`].
    pub fn set_enabled(&self, on: bool) -> Result<(), MemoryError> {
        self.db().set_meta(meta::USER_ENABLED, i64::from(on))
    }

    /// The merged state the settings page shows.
    ///
    /// # Errors
    /// [`MemoryError::Store`].
    pub fn settings(&self) -> Result<MemorySettings, MemoryError> {
        let config = self.config();
        let db = self.db();
        Ok(MemorySettings {
            enabled: config.enabled && db.meta(meta::USER_ENABLED)? != Some(0),
            write_mode: config.write_mode,
            confirm_extracted: config.confirm_extracted,
            active_items: db.count_status(MemoryStatus::Active)?,
            pending_items: db.count_status(MemoryStatus::Pending)?,
            max_items: config.max_items,
        })
    }

    /// Stores one statement the user asked to be remembered (or wrote in the manager).
    /// Explicit and manual statements take effect at once.
    ///
    /// # Errors
    /// [`MemoryError::Disabled`], [`MemoryError::Empty`], [`MemoryError::Sensitive`],
    /// [`MemoryError::PreviouslyForgotten`] or [`MemoryError::Store`].
    pub async fn remember(&self, draft: MemoryDraft) -> Result<MemoryItem, MemoryError> {
        if !self.enabled() {
            return Err(MemoryError::Disabled);
        }
        let item = self.write(draft, "", WriteSource::User)?;
        self.store_embedding(&item).await;
        Ok(item)
    }

    /// The single insertion path. Every caller goes through it, so sanitising, redaction,
    /// tombstones, supersession and the capacity cap cannot be bypassed.
    pub(crate) fn write(
        &self,
        draft: MemoryDraft,
        target: &str,
        source: WriteSource,
    ) -> Result<MemoryItem, MemoryError> {
        let now = self.now();
        let mut content = text::sanitize_content(&draft.content);
        // Notes are about the user: "希望助手始终用英文回答" is kept as "始终用英文回答", and a
        // role-play set-up ("你是一个……助手") is not kept at all.
        content = text::user_centered(&content).unwrap_or_default();
        if content.is_empty() {
            return Err(MemoryError::Empty);
        }
        let (redacted, changed) = text::redact(&content);
        if changed {
            if text::mostly_redacted(&redacted) {
                tracing::info!("memory: dropped a statement that was mostly sensitive material");
                return Err(MemoryError::Sensitive);
            }
            content = text::sanitize_content(&redacted);
        }
        let config = self.config();
        let status = match source {
            WriteSource::Extraction if draft.inferred || config.confirm_extracted => MemoryStatus::Pending,
            _ => MemoryStatus::Active,
        };
        let db = &mut *self.store.lock();
        // Something the user deleted must not come back when distillation re-reads its message;
        // only the background path is gated on the message, an explicit request always wins.
        let mut forgotten = db.has_tombstone(&text::fingerprint(&content))?;
        if !forgotten && source == WriteSource::Extraction && !draft.source_message.is_empty() {
            forgotten = db.has_tombstone_for_message(&draft.source_message, now - REJECTED_MESSAGE_WINDOW)?;
        }
        if forgotten {
            return Err(MemoryError::PreviouslyForgotten);
        }
        let topic = text::sanitize_topic(&draft.topic);
        let key = text::memory_key(&topic, &content);
        let mut existing = if target.is_empty() {
            db.find_live_by_key(&key)?
        } else {
            Some(db.get_item(target)?.ok_or(MemoryError::Conflict)?)
        };
        if let Some(e) = &existing
            && e.status == MemoryStatus::Active
            && text::sanitize_content(&e.content) == content
        {
            return Ok(e.clone());
        }
        // One request ("记住……") can reach the store twice in one task — through memory.remember
        // and through the app's fallback — worded differently and filed under different kinds.
        if existing.is_none() && !draft.source_session.is_empty() && !draft.source_message.is_empty() {
            let same_request = db.live_from_message(&draft.source_session, &draft.source_message)?;
            if let Some(twin) = same_request
                .into_iter()
                .find(|i| text::near_duplicate(&i.content, &content))
            {
                return Ok(twin);
            }
        }
        if existing.is_none() {
            // The same fact often arrives twice worded slightly differently (an explicit request
            // and a later distillation): containment catches what the topic key cannot.
            if let Some((duplicate, incoming_longer)) =
                find_contained_duplicate(db, draft.kind, &content, now)?
            {
                if !incoming_longer
                    && (duplicate.status == MemoryStatus::Active || status == MemoryStatus::Pending)
                {
                    return Ok(duplicate);
                }
                existing = Some(duplicate);
            }
        }
        let mut item = MemoryItem {
            id: uuid::Uuid::new_v4().to_string(),
            kind: draft.kind,
            content,
            topic,
            normalized_key: key,
            importance: draft.importance.clamp(1, 5),
            origin: draft.origin,
            status,
            source_session: draft.source_session,
            source_message: draft.source_message,
            valid_from: now,
            invalid_at: None,
            expires_at: draft.expires_at,
            replaces_id: String::new(),
            superseded_by: String::new(),
            last_used_at: None,
            use_count: 0,
            created_at: now,
            updated_at: now,
        };
        let replaces = existing.map(|e| e.id).unwrap_or_default();
        db.save_item(&mut item, &replaces, now)?;
        enforce_capacity(db, config.max_items, now);
        Ok(item)
    }

    /// Accepts a proposal from the inbox.
    ///
    /// # Errors
    /// [`MemoryError::NotFound`], [`MemoryError::Conflict`] (its target changed or it expired)
    /// or [`MemoryError::Store`].
    pub fn confirm(&self, id: &str) -> Result<MemoryItem, MemoryError> {
        let now = self.now();
        let max_items = self.config().max_items;
        let db = &mut *self.store.lock();
        db.get_item(id)?.ok_or(MemoryError::NotFound)?;
        db.confirm_pending(id, now)?;
        enforce_capacity(db, max_items, now);
        db.get_item(id)?.ok_or(MemoryError::NotFound)
    }

    /// Declines a proposal. It is deleted and tombstoned so the same guess is not proposed again.
    ///
    /// # Errors
    /// As [`forget`](Self::forget).
    pub fn reject(&self, id: &str) -> Result<(), MemoryError> {
        self.forget(id)
    }

    /// Deletes one memory for good, leaving a tombstone (topic and fingerprint only).
    ///
    /// # Errors
    /// [`MemoryError::NotFound`] or [`MemoryError::Store`].
    pub fn forget(&self, id: &str) -> Result<(), MemoryError> {
        let now = self.now();
        let db = &mut *self.store.lock();
        let item = db.get_item(id)?.ok_or(MemoryError::NotFound)?;
        db.add_tombstone(
            &item.topic,
            &text::fingerprint(&item.content),
            &item.source_message,
            now,
        )?;
        db.delete_item(id, now)
    }

    /// Edits one memory from the manager. It becomes `manual`, so a later distillation does not
    /// undo the user's correction; its topic is kept so it can still supersede future ones.
    ///
    /// # Errors
    /// [`MemoryError::NotFound`], [`MemoryError::Empty`], [`MemoryError::Sensitive`] or
    /// [`MemoryError::Store`].
    pub async fn update(&self, id: &str, content: &str, importance: u8) -> Result<MemoryItem, MemoryError> {
        let now = self.now();
        let mut content = text::sanitize_content(content);
        if content.is_empty() {
            return Err(MemoryError::Empty);
        }
        let (redacted, changed) = text::redact(&content);
        if changed {
            if text::mostly_redacted(&redacted) {
                return Err(MemoryError::Sensitive);
            }
            content = text::sanitize_content(&redacted);
        }
        let updated = {
            let db = &mut *self.store.lock();
            let existing = db.get_item(id)?.ok_or(MemoryError::NotFound)?;
            let key = text::memory_key(&existing.topic, &content);
            db.update_content(id, &content, &key, importance.clamp(1, 5), now)?;
            db.get_item(id)?.ok_or(MemoryError::NotFound)?
        };
        self.store_embedding(&updated).await;
        Ok(updated)
    }

    /// Forgets everything, leaving the tombstones an individual delete would (active items
    /// first, so the most important rejections survive the tombstone cap). Returns how many
    /// items were removed.
    ///
    /// # Errors
    /// [`MemoryError::Store`].
    pub fn clear(&self) -> Result<u64, MemoryError> {
        let now = self.now();
        let db = self.db();
        let mut budget = limits::MAX_TOMBSTONES;
        for status in [
            MemoryStatus::Active,
            MemoryStatus::Pending,
            MemoryStatus::Archived,
            MemoryStatus::Superseded,
        ] {
            if budget == 0 {
                break;
            }
            let (items, _) = db.list_items(Some(status), budget, 0)?;
            for item in items {
                db.add_tombstone(
                    &item.topic,
                    &text::fingerprint(&item.content),
                    &item.source_message,
                    now,
                )?;
                budget = budget.saturating_sub(1);
            }
        }
        let removed = db.delete_all_items()?;
        db.delete_all_topics()?;
        db.clear_sessions()?;
        // Forgetting everything includes what was learned from tasks.
        db.conn.execute_batch(
            "DELETE FROM memory_experiences; DELETE FROM memory_observations; DELETE FROM memory_models; \
             DELETE FROM memory_skill_proposals;",
        )?;
        Ok(removed)
    }

    /// One page of the memory manager, newest first, with the total for the status.
    ///
    /// # Errors
    /// [`MemoryError::Store`].
    pub fn list(
        &self,
        status: Option<MemoryStatus>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<MemoryItem>, u64), MemoryError> {
        self.db().list_items(status, limit, offset)
    }

    /// Proposals waiting for the user.
    ///
    /// # Errors
    /// [`MemoryError::Store`].
    pub fn inbox(&self) -> Result<Vec<MemoryItem>, MemoryError> {
        Ok(self
            .db()
            .list_items(Some(MemoryStatus::Pending), limits::MAX_MAX_ITEMS, 0)?
            .0)
    }

    /// Subjects counted but not yet promoted, with the promotion threshold.
    ///
    /// # Errors
    /// [`MemoryError::Store`].
    pub fn topics(&self, limit: usize, offset: usize) -> Result<(Vec<TopicStat>, u64, u32), MemoryError> {
        let (topics, total) = self.db().unpromoted_topics(limit, offset)?;
        Ok((topics, total, self.config().interest_threshold))
    }

    /// Turns a counted subject into an interest without waiting for it to recur.
    ///
    /// # Errors
    /// [`MemoryError::Disabled`], [`MemoryError::NotFound`] or a write error.
    pub async fn promote_topic(&self, id: &str) -> Result<MemoryItem, MemoryError> {
        if !self.enabled() {
            return Err(MemoryError::Disabled);
        }
        let stat = self
            .db()
            .topic_by_id(id)?
            .filter(|t| t.promoted_at.is_none())
            .ok_or(MemoryError::NotFound)?;
        let draft = MemoryDraft {
            kind: MemoryKind::Interest,
            content: stat.topic.clone(),
            topic: stat.topic.clone(),
            importance: 3,
            origin: MemoryOrigin::Manual,
            inferred: false,
            expires_at: None,
            source_session: String::new(),
            source_message: String::new(),
        };
        let item = self.write(draft, "", WriteSource::User)?;
        self.db().mark_topic_promoted(&stat.normalized_key, self.now())?;
        self.store_embedding(&item).await;
        Ok(item)
    }

    /// Stops tracking a subject and remembers the refusal so it is not promoted later.
    ///
    /// # Errors
    /// [`MemoryError::NotFound`] or [`MemoryError::Store`].
    pub fn delete_topic(&self, id: &str) -> Result<(), MemoryError> {
        let now = self.now();
        let db = self.db();
        let stat = db
            .topic_by_id(id)?
            .filter(|t| t.promoted_at.is_none())
            .ok_or(MemoryError::NotFound)?;
        tombstone_topic(&db, &stat, now)?;
        db.delete_topic(id)
    }

    /// Stores a vector for `item` (best effort; the maintenance backfill catches failures).
    pub(crate) async fn store_embedding(&self, item: &MemoryItem) {
        if !self.config().vector_recall {
            return;
        }
        let Some(embedder) = self.deps.embedder.clone() else {
            return;
        };
        let aliases = if item.kind == MemoryKind::Interest {
            self.db()
                .topic_by_key(&text::topic_key(&item.topic))
                .ok()
                .flatten()
                .map(|t| t.aliases)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let text = embeddable_text(item, &aliases);
        if text.is_empty() {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(10), embedder.embed(&text)).await {
            Ok(Ok(vector)) if !vector.is_empty() => {
                let now = self.now();
                if let Err(e) =
                    self.db()
                        .upsert_embedding(&item.id, &item.content, embedder.model_id(), &vector, now)
                {
                    tracing::warn!(error = %e, "memory: store embedding failed");
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "memory: embed failed"),
            Err(_) => tracing::warn!("memory: embed timed out"),
        }
    }
}

/// Records a tombstone for a topic and each of its wordings.
pub(crate) fn tombstone_topic(db: &Store, stat: &TopicStat, now: Millis) -> Result<(), MemoryError> {
    for label in std::iter::once(&stat.topic).chain(&stat.aliases) {
        let fingerprint = text::fingerprint(&text::sanitize_content(label));
        db.add_tombstone(&stat.topic, &fingerprint, "", now)?;
    }
    Ok(())
}

/// A live memory of the same kind whose statement contains, or is contained by, `content`.
/// The flag reports whether the incoming statement is the longer one.
fn find_contained_duplicate(
    db: &Store,
    kind: MemoryKind,
    content: &str,
    now: Millis,
) -> Result<Option<(MemoryItem, bool)>, MemoryError> {
    let normalized = text::normalize_for_match(content);
    if normalized.is_empty() {
        return Ok(None);
    }
    for candidate in db.list_live(kind, 200, now)? {
        let existing = text::normalize_for_match(&candidate.content);
        if existing.is_empty() {
            continue;
        }
        if existing.contains(&normalized) {
            return Ok(Some((candidate, false)));
        }
        if normalized.contains(&existing) {
            return Ok(Some((candidate, true)));
        }
    }
    Ok(None)
}

/// Archives the lowest ranked active items beyond the cap.
fn enforce_capacity(db: &Store, max_items: usize, now: Millis) {
    match db.count_status(MemoryStatus::Active) {
        Ok(count) if count > max_items as u64 => match db.archive_lowest_ranked(max_items, now) {
            Ok(n) => tracing::info!(
                archived = n,
                cap = max_items,
                "memory: archived items over the cap"
            ),
            Err(e) => tracing::warn!(error = %e, "memory: archive overflow failed"),
        },
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "memory: count active failed"),
    }
}

/// What is embedded for an item: "topic：content", plus the other wordings of an interest.
pub(crate) fn embeddable_text(item: &MemoryItem, aliases: &[String]) -> String {
    let topic = text::sanitize_topic(&item.topic);
    let content = text::sanitize_content(&item.content);
    let mut out = if !topic.is_empty() && topic != content {
        format!("{topic}：{content}")
    } else {
        content.clone()
    };
    if out.is_empty() {
        return out;
    }
    let mut seen: Vec<String> = vec![out.clone(), content, topic];
    for alias in aliases {
        let alias = text::sanitize_topic(alias);
        if alias.is_empty() || seen.contains(&alias) {
            continue;
        }
        out.push('；');
        out.push_str(&alias);
        seen.push(alias);
    }
    out
}
