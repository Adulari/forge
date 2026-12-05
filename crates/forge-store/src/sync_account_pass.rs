//! Durable state of the account-first catch-up: a second feed cursor that walks ahead of the
//! history cursor so keys, skills, settings and MCP servers arrive before chat history.

use super::*;

/// Kinds account sync rides on; staged ahead of history during the account-first pass.
const ACCOUNT_KINDS: &str = "'user_setting', 'command', 'skill', 'agent'";

/// Where the account-first pass stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountPass {
    /// The worker has looked at the feed and chosen between "caught up" and "catching up".
    pub decided: bool,
    /// The feed head has been reached once, so account records are no longer missing.
    pub complete: bool,
    /// Feed cursor the account walk has reached (meaningful while catching up).
    pub cursor: i64,
    /// Feed entries the account walk has inspected without downloading history objects.
    pub checked: u64,
}

impl AccountPass {
    pub fn catching_up(&self) -> bool {
        self.decided && !self.complete
    }
}

impl Store {
    pub fn account_pass(&self) -> Result<AccountPass> {
        let row = self
            .lock()?
            .query_row(
                "SELECT state, cursor, checked FROM anywhere_sync_account_pass WHERE singleton = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(match row {
            None => AccountPass::default(),
            Some((state, cursor, checked)) => AccountPass {
                decided: true,
                complete: state == "complete",
                cursor,
                checked: checked.max(0) as u64,
            },
        })
    }

    /// Record the first look at the feed. A device whose history cursor is at the head is already
    /// caught up (`caught_up`) and never walks the feed again; otherwise the account walk starts
    /// at the history cursor, because everything before it was replayed already. Never overwrites
    /// an earlier decision.
    pub fn decide_account_pass(&self, history_cursor: i64, caught_up: bool) -> Result<()> {
        let state = if caught_up { "complete" } else { "catching_up" };
        self.lock()?.execute(
            "INSERT OR IGNORE INTO anywhere_sync_account_pass (singleton, state, cursor, checked)
             VALUES (1, ?1, ?2, 0)",
            (state, history_cursor.max(0)),
        )?;
        Ok(())
    }

    /// Move the account walk forward and add the entries it inspected. The cursor never moves
    /// backwards and a completed pass stays completed.
    pub fn advance_account_pass(&self, cursor: i64, inspected: u64) -> Result<()> {
        let inspected = i64::try_from(inspected).unwrap_or(i64::MAX);
        self.lock()?.execute(
            "UPDATE anywhere_sync_account_pass
             SET cursor = MAX(cursor, ?1), checked = checked + ?2 WHERE singleton = 1",
            (cursor.max(0), inspected),
        )?;
        Ok(())
    }

    /// The feed head was reached, by the account walk or by the history replay itself. Also
    /// records the decision when none was made yet.
    pub fn complete_account_pass(&self, cursor: i64) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO anywhere_sync_account_pass (singleton, state, cursor, checked)
             VALUES (1, 'complete', ?1, 0)
             ON CONFLICT(singleton) DO UPDATE SET state = 'complete'",
            [cursor.max(0)],
        )?;
        Ok(())
    }

    /// Cursors from `cursors` whose record is already staged, so a replay can skip the download.
    pub fn staged_remote_cursors(&self, cursors: &[i64]) -> Result<Vec<i64>> {
        let conn = self.lock()?;
        let mut statement = conn.prepare("SELECT 1 FROM anywhere_sync_remote WHERE cursor = ?1")?;
        let mut staged = Vec::new();
        for cursor in cursors {
            if statement.exists([cursor])? {
                staged.push(*cursor);
            }
        }
        Ok(staged)
    }

    /// Account-kind records staged but not yet applied. While any exist, a reconcile would see a
    /// remote item as absent.
    pub fn unapplied_account_records(&self) -> Result<usize> {
        let sql = format!(
            "SELECT COUNT(*) FROM anywhere_sync_remote r
             LEFT JOIN anywhere_sync_apply a ON a.cursor = r.cursor
             WHERE r.record_kind IN ({ACCOUNT_KINDS}) AND a.cursor IS NULL"
        );
        let count: i64 = self.lock()?.query_row(&sql, [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }
}
