//! SQLite persistence for memory items. Other tables live in `store_aux.rs`.
//!
//! Every method is short and synchronous; the owner keeps the connection behind a mutex that is
//! never held across an `.await`.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use crate::{
    MemoryError,
    model::{MemoryItem, MemoryKind, MemoryOrigin, MemoryStatus, Millis},
};

/// Bump when the schema changes; `migrate` brings older files forward.
pub(crate) const SCHEMA_VERSION: i64 = 3;

const ITEM_COLUMNS: &str = "id, kind, content, topic, normalized_key, importance, origin, status, \
     source_session, source_message, valid_from, invalid_at, expires_at, replaces_id, superseded_by, \
     last_used_at, use_count, created_at, updated_at";

const NOT_EXPIRED: &str = "(expires_at IS NULL OR expires_at > ?1)";

pub(crate) struct Store {
    pub(crate) conn: Connection,
}

fn item_from_row(row: &Row<'_>) -> rusqlite::Result<MemoryItem> {
    let kind: String = row.get(1)?;
    let origin: String = row.get(6)?;
    let status: String = row.get(7)?;
    let importance: i64 = row.get(5)?;
    let use_count: i64 = row.get(16)?;
    Ok(MemoryItem {
        id: row.get(0)?,
        kind: MemoryKind::parse(&kind),
        content: row.get(2)?,
        topic: row.get(3)?,
        normalized_key: row.get(4)?,
        importance: importance.clamp(1, 5) as u8,
        origin: MemoryOrigin::parse(&origin),
        status: MemoryStatus::parse(&status),
        source_session: row.get(8)?,
        source_message: row.get(9)?,
        valid_from: row.get(10)?,
        invalid_at: row.get(11)?,
        expires_at: row.get(12)?,
        replaces_id: row.get(13)?,
        superseded_by: row.get(14)?,
        last_used_at: row.get(15)?,
        use_count: use_count.max(0) as u32,
        created_at: row.get(17)?,
        updated_at: row.get(18)?,
    })
}

fn placeholders(start: usize, n: usize) -> String {
    (start..start + n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

impl Store {
    pub(crate) fn open(path: &Path) -> Result<Self, MemoryError> {
        Self::init(Connection::open(path)?)
    }

    pub(crate) fn open_in_memory() -> Result<Self, MemoryError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, MemoryError> {
        // Other processes (the guard's upkeep worker, its health check) use the same file.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<(), MemoryError> {
        let version: i64 = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version < 1 {
            self.conn.execute_batch(include_str!("schema_v1.sql"))?;
        }
        if version < 2 {
            self.conn.execute_batch(include_str!("schema_v2.sql"))?;
        }
        if version < 3 {
            self.conn.execute_batch(include_str!("schema_v3.sql"))?;
        }
        self.conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(())
    }

    fn query_items(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<MemoryItem>, MemoryError> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = stmt.query_map(params, item_from_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub(crate) fn get_item(&self, id: &str) -> Result<Option<MemoryItem>, MemoryError> {
        let sql = format!("SELECT {ITEM_COLUMNS} FROM memory_items WHERE id = ?1");
        Ok(self.conn.query_row(&sql, [id], item_from_row).optional()?)
    }

    /// Active, unexpired items of `kinds`, most important first.
    pub(crate) fn list_active_by_kinds(
        &self,
        kinds: &[MemoryKind],
        limit: usize,
        now: Millis,
    ) -> Result<Vec<MemoryItem>, MemoryError> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM memory_items WHERE status = 'active' AND {NOT_EXPIRED} \
             AND kind IN ({}) ORDER BY importance DESC, valid_from DESC, rowid DESC LIMIT {}",
            placeholders(2, kinds.len()),
            limit.max(1)
        );
        let mut values: Vec<rusqlite::types::Value> = vec![now.into()];
        values.extend(kinds.iter().map(|k| k.as_str().to_owned().into()));
        self.query_items(&sql, params_from_iter(values))
    }

    /// What the resident block is built from: standing kinds, plus anything the user explicitly
    /// asked to remember whatever its kind.
    pub(crate) fn list_active_resident(
        &self,
        limit: usize,
        now: Millis,
    ) -> Result<Vec<MemoryItem>, MemoryError> {
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM memory_items WHERE status = 'active' AND {NOT_EXPIRED} \
             AND (kind IN ('profile','preference','interest') OR origin = 'explicit') \
             ORDER BY importance DESC, valid_from DESC, rowid DESC LIMIT ?2"
        );
        self.query_items(&sql, params![now, limit as i64])
    }

    /// One page for the memory manager, newest first; `total` counts the whole status.
    pub(crate) fn list_items(
        &self,
        status: Option<MemoryStatus>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<MemoryItem>, u64), MemoryError> {
        let (filter, value) = match status {
            Some(s) => ("WHERE status = ?1", s.as_str()),
            None => ("WHERE ?1 = ?1", ""),
        };
        let total: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM memory_items {filter}"),
            [value],
            |r| r.get(0),
        )?;
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM memory_items {filter} ORDER BY valid_from DESC, rowid DESC LIMIT ?2 OFFSET ?3"
        );
        let items = self.query_items(&sql, params![value, limit.max(1) as i64, offset as i64])?;
        Ok((items, total.max(0) as u64))
    }

    /// Items of one kind the user can currently see (active or awaiting confirmation).
    pub(crate) fn list_live(
        &self,
        kind: MemoryKind,
        limit: usize,
        now: Millis,
    ) -> Result<Vec<MemoryItem>, MemoryError> {
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM memory_items WHERE status IN ('active','pending') AND {NOT_EXPIRED} \
             AND kind = ?2 ORDER BY importance DESC, valid_from DESC, rowid DESC LIMIT ?3"
        );
        self.query_items(&sql, params![now, kind.as_str(), limit as i64])
    }

    /// Live items written from one message (or task) of one conversation.
    pub(crate) fn live_from_message(
        &self,
        session: &str,
        message: &str,
    ) -> Result<Vec<MemoryItem>, MemoryError> {
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM memory_items WHERE status IN ('active','pending') \
             AND source_session = ?1 AND source_message = ?2 ORDER BY rowid"
        );
        self.query_items(&sql, params![session, message])
    }

    /// The newest live item filed under `key`.
    pub(crate) fn find_live_by_key(&self, key: &str) -> Result<Option<MemoryItem>, MemoryError> {
        if key.is_empty() {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM memory_items WHERE status IN ('active','pending') AND normalized_key = ?1 \
             ORDER BY valid_from DESC, rowid DESC LIMIT 1"
        );
        Ok(self.query_items(&sql, [key])?.into_iter().next())
    }

    pub(crate) fn count_status(&self, status: MemoryStatus) -> Result<u64, MemoryError> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memory_items WHERE status = ?1",
            [status.as_str()],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// Stores `item`, retiring whatever it replaces, in one transaction.
    ///
    /// A pending proposal records the active item it would replace and retires nothing active;
    /// it may replace an earlier proposal. Saving the same statement twice returns the stored
    /// row in `item`.
    pub(crate) fn save_item(
        &mut self,
        item: &mut MemoryItem,
        replaces: &str,
        now: Millis,
    ) -> Result<(), MemoryError> {
        let tx = self.conn.transaction()?;
        let get = |id: &str| -> Result<Option<MemoryItem>, MemoryError> {
            let sql = format!("SELECT {ITEM_COLUMNS} FROM memory_items WHERE id = ?1");
            Ok(tx.query_row(&sql, [id], item_from_row).optional()?)
        };
        let mut target: Option<MemoryItem> = None;
        if !replaces.is_empty() {
            let found = get(replaces)?.ok_or(MemoryError::Conflict)?;
            if !matches!(found.status, MemoryStatus::Active | MemoryStatus::Pending) {
                // A replayed decision: hand back its replacement instead of writing it twice.
                if !found.superseded_by.is_empty()
                    && let Some(replacement) = get(&found.superseded_by)?
                    && replacement.status == item.status
                    && replacement.content == item.content
                {
                    *item = replacement;
                    return Ok(());
                }
                return Err(MemoryError::Conflict);
            }
            target = Some(found);
        }
        let live: Vec<MemoryItem> = {
            let sql = format!(
                "SELECT {ITEM_COLUMNS} FROM memory_items WHERE normalized_key = ?1 AND status IN ('active','pending')"
            );
            let mut stmt = tx.prepare(&sql)?;
            stmt.query_map([&item.normalized_key], item_from_row)?
                .collect::<Result<_, _>>()?
        };
        if let Some(same) = live
            .iter()
            .find(|old| old.content == item.content && old.status == item.status)
        {
            *item = same.clone();
            return Ok(());
        }
        if item.status == MemoryStatus::Pending {
            item.replaces_id = match &target {
                Some(t) if t.status == MemoryStatus::Active => t.id.clone(),
                Some(t) => t.replaces_id.clone(),
                None => String::new(),
            };
            if item.replaces_id.is_empty()
                && let Some(active) = live.iter().find(|o| o.status == MemoryStatus::Active)
            {
                item.replaces_id = active.id.clone();
            }
        }
        tx.execute(
            &format!("INSERT INTO memory_items ({ITEM_COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)"),
            params![
                item.id, item.kind.as_str(), item.content, item.topic, item.normalized_key,
                i64::from(item.importance), item.origin.as_str(), item.status.as_str(), item.source_session,
                item.source_message, item.valid_from, item.invalid_at, item.expires_at, item.replaces_id,
                item.superseded_by, item.last_used_at, i64::from(item.use_count), item.created_at, item.updated_at,
            ],
        )?;
        let mut retire: Vec<String> = Vec::new();
        if let Some(t) = &target
            && !t.replaces_id.is_empty()
            && item.status == MemoryStatus::Active
        {
            retire.push(t.replaces_id.clone());
        }
        for old in live.iter().chain(target.iter()) {
            if item.status == MemoryStatus::Pending && old.status == MemoryStatus::Active {
                continue;
            }
            retire.push(old.id.clone());
        }
        if !retire.is_empty() {
            let list = placeholders(4, retire.len());
            let sql = format!(
                "UPDATE memory_items SET status = 'superseded', invalid_at = ?1, superseded_by = ?2, updated_at = ?1 \
                 WHERE id <> ?3 AND (id IN ({list}) OR replaces_id IN ({list})) AND status IN ('active','pending')"
            );
            let mut values: Vec<rusqlite::types::Value> =
                vec![now.into(), item.id.clone().into(), item.id.clone().into()];
            values.extend(retire.into_iter().map(Into::into));
            tx.execute(&sql, params_from_iter(values))?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Accepts a proposal: retires what it replaces and anything else live under its key.
    pub(crate) fn confirm_pending(&mut self, id: &str, now: Millis) -> Result<(), MemoryError> {
        let tx = self.conn.transaction()?;
        let sql = format!("SELECT {ITEM_COLUMNS} FROM memory_items WHERE id = ?1");
        let item = tx
            .query_row(&sql, [id], item_from_row)
            .optional()?
            .ok_or(MemoryError::NotFound)?;
        if item.status == MemoryStatus::Active {
            return Ok(());
        }
        if item.status != MemoryStatus::Pending || item.expires_at.is_some_and(|e| e <= now) {
            return Err(MemoryError::Conflict);
        }
        if !item.replaces_id.is_empty() {
            let status: Option<String> = tx
                .query_row(
                    "SELECT status FROM memory_items WHERE id = ?1",
                    [&item.replaces_id],
                    |r| r.get(0),
                )
                .optional()?;
            if status.as_deref() != Some("active") {
                return Err(MemoryError::Conflict);
            }
        }
        tx.execute(
            "UPDATE memory_items SET status = 'superseded', invalid_at = ?1, superseded_by = ?2, updated_at = ?1 \
             WHERE id <> ?2 AND (normalized_key = ?3 OR id = ?4 OR (replaces_id <> '' AND replaces_id = ?4)) \
             AND status IN ('active','pending')",
            params![now, id, item.normalized_key, item.replaces_id],
        )?;
        tx.execute(
            "UPDATE memory_items SET status = 'active', updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A manual edit: the item becomes `manual`, its vector is dropped when the wording changed,
    /// and proposals built on its old wording are retired.
    pub(crate) fn update_content(
        &mut self,
        id: &str,
        content: &str,
        key: &str,
        importance: u8,
        now: Millis,
    ) -> Result<(), MemoryError> {
        let tx = self.conn.transaction()?;
        let current: Option<String> = tx
            .query_row("SELECT content FROM memory_items WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        let current = current.ok_or(MemoryError::NotFound)?;
        if current != content {
            tx.execute("DELETE FROM memory_embeddings WHERE item_id = ?1", [id])?;
            tx.execute(
                "UPDATE memory_items SET status = 'superseded', invalid_at = ?1, superseded_by = ?2, updated_at = ?1 \
                 WHERE replaces_id = ?2 AND status = 'pending'",
                params![now, id],
            )?;
        }
        tx.execute(
            "UPDATE memory_items SET content = ?1, normalized_key = ?2, importance = ?3, origin = 'manual', \
             updated_at = ?4 WHERE id = ?5",
            params![content, key, i64::from(importance), now, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn set_importance(&self, id: &str, importance: u8, now: Millis) -> Result<(), MemoryError> {
        self.conn.execute(
            "UPDATE memory_items SET importance = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(importance), now, id],
        )?;
        Ok(())
    }

    /// Retires an active item (or the proposals pointing at it) without deleting it.
    pub(crate) fn supersede(&self, id: &str, by: &str, now: Millis) -> Result<(), MemoryError> {
        self.conn.execute(
            "UPDATE memory_items SET status = 'superseded', invalid_at = ?1, superseded_by = ?2, updated_at = ?1 \
             WHERE (id = ?3 AND status = 'active') OR (replaces_id = ?3 AND status = 'pending')",
            params![now, by, id],
        )?;
        Ok(())
    }

    pub(crate) fn delete_item(&mut self, id: &str, now: Millis) -> Result<(), MemoryError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE memory_items SET status = 'superseded', invalid_at = ?1 WHERE replaces_id = ?2 AND status = 'pending'",
            params![now, id],
        )?;
        tx.execute("DELETE FROM memory_embeddings WHERE item_id = ?1", [id])?;
        tx.execute("DELETE FROM memory_items WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn delete_all_items(&self) -> Result<u64, MemoryError> {
        self.conn.execute("DELETE FROM memory_embeddings", [])?;
        Ok(self.conn.execute("DELETE FROM memory_items", [])? as u64)
    }

    pub(crate) fn touch_used(&self, ids: &[String], now: Millis) -> Result<(), MemoryError> {
        if ids.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "UPDATE memory_items SET last_used_at = ?1, use_count = use_count + 1 WHERE id IN ({})",
            placeholders(2, ids.len())
        );
        let mut values: Vec<rusqlite::types::Value> = vec![now.into()];
        values.extend(ids.iter().cloned().map(Into::into));
        self.conn.execute(&sql, params_from_iter(values))?;
        Ok(())
    }

    /// Keeps the `keep` best active items (importance, then recent use, then recency) and
    /// archives the rest. The only automatic forgetting.
    pub(crate) fn archive_lowest_ranked(&self, keep: usize, now: Millis) -> Result<u64, MemoryError> {
        let n = self.conn.execute(
            "UPDATE memory_items SET status = 'archived', updated_at = ?1 WHERE status = 'active' AND id NOT IN \
             (SELECT id FROM memory_items WHERE status = 'active' \
              ORDER BY importance DESC, COALESCE(last_used_at, valid_from) DESC, valid_from DESC, rowid DESC LIMIT ?2)",
            params![now, keep as i64],
        )?;
        Ok(n as u64)
    }

    pub(crate) fn expire_overdue(&self, now: Millis) -> Result<u64, MemoryError> {
        let n = self.conn.execute(
            "UPDATE memory_items SET status = 'archived', updated_at = ?1 \
             WHERE status = 'active' AND expires_at IS NOT NULL AND expires_at <= ?1",
            [now],
        )?;
        Ok(n as u64)
    }
}
