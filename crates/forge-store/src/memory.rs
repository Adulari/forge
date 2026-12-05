//! Auto-memory: durable, cross-session facts persisted in the store and scoped per project (or
//! `global`), with keyword + salience + recency recall. The `memory` table is declared in
//! `schema.rs`. Recall ranks by keyword overlap with the current prompt, then salience, then
//! recency — so the mesh injects only the few MOST relevant memories, not every note (the edge over
//! a dump-everything memory file). Repeated facts auto-dedup and bump salience instead of piling up.

use std::collections::HashSet;

use rusqlite::{Connection, TransactionBehavior};

use crate::{
    append_sync_revision, sync_json, with_busy_retry, Store, StoreError, SyncJournalOperation,
};

type Result<T> = std::result::Result<T, StoreError>;

/// A stored memory entry.
#[derive(Debug, Clone)]
pub struct Memory {
    pub id: String,
    pub scope: String,
    pub kind: String,
    pub text: String,
    pub source_session: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub salience: f64,
}

/// What [`Store::add_memory_outcome`] did: the row now holding the fact, the text stored on it,
/// and whether it merged into an existing near-duplicate rather than inserting a new row.
#[derive(Debug, Clone)]
pub struct MemoryAdded {
    pub id: String,
    pub text: String,
    pub duplicate: bool,
}

/// Jaccard token-overlap at or above this counts two memory texts as the same fact (dedup + bump).
const DUP_JACCARD: f64 = 0.6;

/// Max memories retained per scope. Unlike session/message, the `memory` table (schema.rs) has no
/// automatic expiry otherwise, so a scope would accumulate rows forever; this both bounds storage
/// growth and caps the cost of [`Store::find_duplicate_memory`]'s per-row Jaccard scan, which runs
/// on every insert. Least-salient, then least-recently-updated, rows are evicted first past the cap.
const MEMORY_SCOPE_CAP: i64 = 500;

impl Store {
    /// Add a memory, or — if a near-duplicate already exists in the same scope — bump that one's
    /// salience + recency instead of inserting a second copy (auto-curation). Returns the row id.
    pub fn add_memory(
        &self,
        scope: &str,
        kind: &str,
        text: &str,
        source_session: &str,
    ) -> Result<String> {
        self.add_memory_outcome(scope, kind, text, source_session)
            .map(|outcome| outcome.id)
    }

    /// [`Store::add_memory`] that also reports whether the text matched an existing memory (and
    /// then which text is actually stored), so a caller can tell the person "already remembered"
    /// instead of echoing text that was never written.
    pub fn add_memory_outcome(
        &self,
        scope: &str,
        kind: &str,
        text: &str,
        source_session: &str,
    ) -> Result<MemoryAdded> {
        let text = text.trim();
        if text.is_empty() {
            return Err(StoreError::InvalidValue("empty memory text".into()));
        }
        let id = forge_types::new_id();
        with_busy_retry(|| {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let outcome = if let Some(existing) = find_duplicate_memory_on(&tx, scope, text)? {
                tx.execute(
                    "UPDATE memory SET salience = min(1.0, salience + 0.1), \
                     updated_at = strftime('%s','now') WHERE id = ?1",
                    [&existing],
                )?;
                let stored_text: String =
                    tx.query_row("SELECT text FROM memory WHERE id = ?1", [&existing], |r| {
                        r.get(0)
                    })?;
                MemoryAdded {
                    id: existing,
                    text: stored_text,
                    duplicate: true,
                }
            } else {
                tx.execute(
                    "INSERT INTO memory (id, scope, kind, text, source_session) VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![&id, scope, kind, text, source_session],
                )?;
                MemoryAdded {
                    id: id.clone(),
                    text: text.to_string(),
                    duplicate: false,
                }
            };
            append_memory_snapshot(&tx, &outcome.id)?;
            evict_memories_over_cap_on(&tx, scope)?;
            tx.commit()?;
            Ok(outcome)
        })
    }

    /// Like `add_memory`, but also stores the embedding vector (little-endian f32 bytes) on the
    /// row. An empty `embedding` delegates to `add_memory` (NULL embedding). On a dedup hit the
    /// existing row's embedding is overwritten with the new one — the latest write wins.
    pub fn add_memory_with_embedding(
        &self,
        scope: &str,
        kind: &str,
        text: &str,
        source_session: &str,
        embedding: &[f32],
    ) -> Result<String> {
        if embedding.is_empty() {
            return self.add_memory(scope, kind, text, source_session);
        }
        let text = text.trim();
        if text.is_empty() {
            return Err(StoreError::InvalidValue("empty memory text".into()));
        }
        let bytes = f32_to_le_bytes(embedding);
        let id = forge_types::new_id();
        with_busy_retry(|| {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let stored_id = if let Some(existing) = find_duplicate_memory_on(&tx, scope, text)? {
                tx.execute(
                    "UPDATE memory SET salience = min(1.0, salience + 0.1), \
                     updated_at = strftime('%s','now'), embedding = ?2 WHERE id = ?1",
                    rusqlite::params![&existing, &bytes],
                )?;
                existing
            } else {
                tx.execute(
                    "INSERT INTO memory (id, scope, kind, text, source_session, embedding) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    rusqlite::params![&id, scope, kind, text, source_session, &bytes],
                )?;
                id.clone()
            };
            append_memory_snapshot(&tx, &stored_id)?;
            evict_memories_over_cap_on(&tx, scope)?;
            tx.commit()?;
            Ok(stored_id)
        })
    }

    /// The id of the memory in `scope` that `text` would merge into as the same fact, without
    /// writing anything.
    pub fn find_duplicate_memory(&self, scope: &str, text: &str) -> Result<Option<String>> {
        let conn = self.lock()?;
        find_duplicate_memory_on(&conn, scope, text.trim())
    }

    /// All memories in a scope, most-salient + most-recent first.
    pub fn list_memories(&self, scope: &str) -> Result<Vec<Memory>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, scope, kind, text, source_session, created_at, updated_at, salience \
             FROM memory WHERE scope = ?1 ORDER BY salience DESC, updated_at DESC",
        )?;
        let rows = stmt.query_map([scope], row_to_memory)?;
        Ok(rows.filter_map(std::result::Result::ok).collect())
    }

    /// The `limit` memories in `scope` most RELEVANT to `query`: keyword overlap first, then
    /// salience, then recency. Empty `query` falls back to salience+recency order. This is what the
    /// turn-start recall injects — a few targeted memories, not the whole set.
    pub fn recall_memories(&self, scope: &str, query: &str, limit: usize) -> Result<Vec<Memory>> {
        let q = tokenize(query);
        let mut all = self.list_memories(scope)?;
        if !q.is_empty() {
            all.sort_by(|a, b| {
                overlap(&q, &tokenize(&b.text))
                    .cmp(&overlap(&q, &tokenize(&a.text)))
                    .then(b.salience.total_cmp(&a.salience))
                    .then(b.updated_at.cmp(&a.updated_at))
            });
        }
        all.truncate(limit);
        Ok(all)
    }

    /// Memories in `scope` sharing at least one keyword with `query`, ranked by overlap (for
    /// `forge memory search`).
    pub fn search_memories(&self, scope: &str, query: &str, limit: usize) -> Result<Vec<Memory>> {
        let q = tokenize(query);
        let mut hits: Vec<Memory> = self
            .list_memories(scope)?
            .into_iter()
            .filter(|m| overlap(&q, &tokenize(&m.text)) > 0)
            .collect();
        hits.sort_by_key(|m| std::cmp::Reverse(overlap(&q, &tokenize(&m.text))));
        hits.truncate(limit);
        Ok(hits)
    }

    /// The `limit` memories in `scope` nearest to `query_embedding` by cosine similarity. Rows
    /// with a NULL, empty, or length-mismatched embedding rank last (after all rankable rows).
    pub fn recall_semantic(
        &self,
        scope: &str,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<Memory>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, scope, kind, text, source_session, created_at, updated_at, salience, \
             embedding FROM memory WHERE scope = ?1",
        )?;
        let rows = stmt.query_map([scope], |r| {
            let mem = row_to_memory(r)?;
            let blob: Option<Vec<u8>> = r.get(8)?;
            Ok((mem, blob))
        })?;
        let mut scored: Vec<(f32, Memory)> = Vec::new();
        for row in rows.flatten() {
            let (mem, blob) = row;
            let score = match blob {
                Some(b) if !b.is_empty() => {
                    let v = le_bytes_to_f32(&b);
                    if v.len() != query_embedding.len() {
                        f32::NEG_INFINITY
                    } else {
                        cosine_similarity(query_embedding, &v)
                    }
                }
                _ => f32::NEG_INFINITY,
            };
            scored.push((score, mem));
        }
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        Ok(scored.into_iter().map(|(_, m)| m).take(limit).collect())
    }

    /// Delete one memory by id. `Ok(true)` if a row was removed.
    pub fn delete_memory(&self, id: &str) -> Result<bool> {
        with_busy_retry(|| {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let deleted = tx.execute("DELETE FROM memory WHERE id = ?1", [id])? > 0;
            if deleted {
                append_sync_revision(&tx, "memory", id, SyncJournalOperation::Tombstone, &[])?;
            }
            tx.commit()?;
            Ok(deleted)
        })
    }

    /// Delete every memory in a scope. Returns how many were removed.
    pub fn clear_memories(&self, scope: &str) -> Result<usize> {
        with_busy_retry(|| {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let ids = {
                let mut statement = tx.prepare("SELECT id FROM memory WHERE scope = ?1")?;
                let ids = statement
                    .query_map([scope], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                ids
            };
            let deleted = tx.execute("DELETE FROM memory WHERE scope = ?1", [scope])?;
            for id in &ids {
                append_sync_revision(&tx, "memory", id, SyncJournalOperation::Tombstone, &[])?;
            }
            tx.commit()?;
            Ok(deleted)
        })
    }

    /// Copy the memories of `from` that `to` lacks (near-duplicates count as present, and are
    /// left untouched rather than bumped) into `to`, keeping kind, salience and embedding.
    /// `from` is not modified. Returns how many were copied.
    pub fn copy_missing_memories(&self, from: &str, to: &str) -> Result<usize> {
        if from == to {
            return Ok(0);
        }
        with_busy_retry(|| {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let rows = {
                let mut statement = tx.prepare(
                    "SELECT kind, text, source_session, salience, embedding FROM memory \
                     WHERE scope = ?1 ORDER BY salience DESC, updated_at DESC",
                )?;
                let rows = statement
                    .query_map([from], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, f64>(3)?,
                            r.get::<_, Option<Vec<u8>>>(4)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let mut copied = 0;
            for (kind, text, source_session, salience, embedding) in rows {
                if find_duplicate_memory_on(&tx, to, &text)?.is_some() {
                    continue;
                }
                let id = forge_types::new_id();
                tx.execute(
                    "INSERT INTO memory (id, scope, kind, text, source_session, salience, embedding) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![&id, to, kind, text, source_session, salience, embedding],
                )?;
                append_memory_snapshot(&tx, &id)?;
                copied += 1;
            }
            if copied > 0 {
                evict_memories_over_cap_on(&tx, to)?;
            }
            tx.commit()?;
            Ok(copied)
        })
    }

    /// Number of memories stored in a scope.
    pub fn count_memories(&self, scope: &str) -> Result<i64> {
        Ok(self.lock()?.query_row(
            "SELECT COUNT(*) FROM memory WHERE scope = ?1",
            [scope],
            |r| r.get(0),
        )?)
    }
}

fn find_duplicate_memory_on(conn: &Connection, scope: &str, text: &str) -> Result<Option<String>> {
    let want = tokenize(text);
    if want.is_empty() {
        return Ok(None);
    }
    let mut statement = conn.prepare("SELECT id, text FROM memory WHERE scope = ?1")?;
    let rows = statement.query_map([scope], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows.flatten() {
        if jaccard(&want, &tokenize(&row.1)) >= DUP_JACCARD {
            return Ok(Some(row.0));
        }
    }
    Ok(None)
}

fn append_memory_snapshot(conn: &Connection, id: &str) -> Result<()> {
    let payload = conn.query_row(
        "SELECT id, scope, kind, text, source_session, created_at, updated_at, salience
         FROM memory WHERE id = ?1",
        [id],
        |row| {
            Ok(serde_json::json!({
                "id": row.get::<_, String>(0)?,
                "scope": row.get::<_, String>(1)?,
                "kind": row.get::<_, String>(2)?,
                "text": row.get::<_, String>(3)?,
                "source_session": row.get::<_, String>(4)?,
                "created_at": row.get::<_, i64>(5)?,
                "updated_at": row.get::<_, i64>(6)?,
                "salience": row.get::<_, f64>(7)?,
            }))
        },
    )?;
    let payload = sync_json(payload)?;
    append_sync_revision(conn, "memory", id, SyncJournalOperation::Upsert, &payload)
}

fn evict_memories_over_cap_on(conn: &Connection, scope: &str) -> Result<()> {
    let ids = {
        let mut statement = conn.prepare(
            "SELECT id FROM memory WHERE scope = ?1 AND id NOT IN (
                 SELECT id FROM memory WHERE scope = ?1
                 ORDER BY salience DESC, updated_at DESC LIMIT ?2
             )",
        )?;
        let ids = statement
            .query_map(rusqlite::params![scope, MEMORY_SCOPE_CAP], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids
    };
    for id in &ids {
        conn.execute("DELETE FROM memory WHERE id = ?1", [id])?;
        append_sync_revision(conn, "memory", id, SyncJournalOperation::Tombstone, &[])?;
    }
    Ok(())
}

fn row_to_memory(r: &rusqlite::Row) -> rusqlite::Result<Memory> {
    Ok(Memory {
        id: r.get(0)?,
        scope: r.get(1)?,
        kind: r.get(2)?,
        text: r.get(3)?,
        source_session: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
        salience: r.get(7)?,
    })
}

/// Lowercase alphanumeric tokens of length ≥3 (drops stop-ish short words and punctuation).
fn tokenize(s: &str) -> HashSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 3)
        .map(str::to_string)
        .collect()
}

fn overlap(a: &HashSet<String>, b: &HashSet<String>) -> usize {
    a.intersection(b).count()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let u = a.union(b).count();
    if u == 0 {
        0.0
    } else {
        a.intersection(b).count() as f64 / u as f64
    }
}

/// Pack `v` as 4 little-endian bytes per f32 (matches the `embedding BLOB` column convention).
fn f32_to_le_bytes(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// Decode a little-endian f32 blob back into a vector. Trailing bytes that don't fill a 4-byte
/// chunk are dropped (the column is always written by `f32_to_le_bytes`, so this is just a
/// safety net for hand-edited rows).
fn le_bytes_to_f32(b: &[u8]) -> Vec<f32> {
    let (chunks, _rest) = b.as_chunks::<4>();
    chunks.iter().copied().map(f32::from_le_bytes).collect()
}

/// Cosine similarity in `[-1.0, 1.0]`. Returns `-1.0` when lengths differ or either vector has
/// zero norm — callers can treat that as "not comparable" and rank such rows last.
fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return -1.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 {
        -1.0
    } else {
        dot / denom
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    #[test]
    fn the_outcome_names_the_stored_text_and_whether_it_merged() {
        let s = store();
        let first = s
            .add_memory_outcome("proj", "fact", "always use tabs", "m")
            .unwrap();
        assert!(!first.duplicate);
        let again = s
            .add_memory_outcome("proj", "fact", "Always   use tabs", "m")
            .unwrap();
        assert!(again.duplicate);
        assert_eq!(again.id, first.id);
        assert_eq!(
            again.text, "always use tabs",
            "the row keeps its original text"
        );
        let empty = s
            .add_memory_outcome("proj", "fact", "   ", "m")
            .unwrap_err();
        assert!(
            !empty.to_string().contains("connection pool"),
            "an empty text is invalid input, not a pool failure: {empty}"
        );
    }

    #[test]
    fn add_list_and_dedup_bumps_salience() {
        let s = store();
        let id1 = s
            .add_memory(
                "proj",
                "preference",
                "user prefers tabs over spaces",
                "sess1",
            )
            .unwrap();
        // A near-duplicate fact updates the same row instead of inserting a second.
        let id2 = s
            .add_memory(
                "proj",
                "preference",
                "the user prefers tabs over spaces always",
                "sess2",
            )
            .unwrap();
        assert_eq!(id1, id2, "near-duplicate must update, not insert");
        assert_eq!(s.count_memories("proj").unwrap(), 1);
        // A distinct fact is a new row.
        s.add_memory("proj", "decision", "deploys happen on fridays", "sess1")
            .unwrap();
        assert_eq!(s.count_memories("proj").unwrap(), 2);
        // Scope isolation.
        assert_eq!(s.count_memories("other").unwrap(), 0);
    }

    #[test]
    fn recall_ranks_by_keyword_overlap() {
        let s = store();
        s.add_memory("p", "fact", "the database is postgres on port 5432", "x")
            .unwrap();
        s.add_memory("p", "fact", "the frontend uses react and vite", "x")
            .unwrap();
        let hits = s
            .recall_memories("p", "what database do we use", 1)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].text.contains("postgres"),
            "most keyword-relevant first: {hits:?}"
        );
    }

    #[test]
    fn search_filters_to_keyword_matches() {
        let s = store();
        s.add_memory("p", "fact", "the database is postgres", "x")
            .unwrap();
        s.add_memory("p", "fact", "the frontend uses react", "x")
            .unwrap();
        let hits = s.search_memories("p", "react", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].text.contains("react"));
    }

    #[test]
    fn delete_and_clear() {
        let s = store();
        let id = s
            .add_memory("p", "fact", "alpha bravo charlie", "x")
            .unwrap();
        assert!(s.delete_memory(&id).unwrap());
        assert!(!s.delete_memory(&id).unwrap());
        s.add_memory("p", "fact", "delta echo foxtrot", "x")
            .unwrap();
        s.add_memory("p", "fact", "golf hotel india", "x").unwrap();
        assert_eq!(s.clear_memories("p").unwrap(), 2);
    }

    #[test]
    fn add_memory_evicts_least_salient_past_scope_cap() {
        let s = store();
        for i in 0..(MEMORY_SCOPE_CAP + 5) {
            // Token must be unique per row (tokenize drops alphanumeric runs under 3 chars, so a
            // bare digit like "i" would collapse and every row would look like a duplicate).
            s.add_memory("p", "fact", &format!("distinctfact{i}xyzzy"), "x")
                .unwrap();
        }
        assert_eq!(
            s.count_memories("p").unwrap(),
            MEMORY_SCOPE_CAP,
            "scope must never accumulate past the cap"
        );
    }

    #[test]
    fn f32_round_trips_through_bytes() {
        let v = [1.0f32, -0.5, 0.25, 0.0, -std::f32::consts::PI];
        let bytes = f32_to_le_bytes(&v);
        assert_eq!(bytes.len(), v.len() * 4);
        let back = le_bytes_to_f32(&bytes);
        assert_eq!(back, v.to_vec());
    }

    #[test]
    fn cosine_similarity_higher_for_nearer_vector() {
        let q = [1.0f32, 0.0, 0.0];
        let near = [0.99, 0.01, 0.0];
        let far = [-1.0, 0.0, 0.0];
        let s_near = cosine_similarity(&q, &near);
        let s_far = cosine_similarity(&q, &far);
        assert!(s_near > s_far, "near {s_near} should beat far {s_far}");
        // Length mismatch and zero-norm both return -1.0.
        assert_eq!(cosine_similarity(&q, &[1.0, 0.0]), -1.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[0.0, 0.0]), -1.0);
    }

    #[test]
    fn recall_semantic_ranks_by_cosine_and_pushes_no_embedding_last() {
        let s = store();
        // Two memories with embeddings: one near the query, one orthogonal.
        s.add_memory_with_embedding(
            "p",
            "fact",
            "the database is postgres on port 5432",
            "x",
            &[1.0, 0.0, 0.0],
        )
        .unwrap();
        s.add_memory_with_embedding(
            "p",
            "fact",
            "the frontend uses react and vite",
            "x",
            &[0.0, 1.0, 0.0],
        )
        .unwrap();
        // One memory with NO embedding — must rank last.
        s.add_memory("p", "fact", "deploys happen on fridays", "x")
            .unwrap();

        let hits = s.recall_semantic("p", &[0.9, 0.1, 0.0], 3).unwrap();
        assert_eq!(hits.len(), 3);
        assert!(
            hits[0].text.contains("postgres"),
            "nearest embedding first: got {:?}",
            hits.iter().map(|m| &m.text).collect::<Vec<_>>()
        );
        assert!(
            hits[2].text.contains("fridays"),
            "no-embedding memory must rank last: got {:?}",
            hits.iter().map(|m| &m.text).collect::<Vec<_>>()
        );
    }
}
