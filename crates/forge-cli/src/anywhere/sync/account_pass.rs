//! Account-first catch-up. A device that joins an account with a long history replays the feed
//! from cursor 0, so its keys, skills, settings and MCP servers sat behind hundreds of thousands
//! of message rows. This pass walks the feed's METADATA on its own persisted cursor, downloads and
//! stages only the account-sync record kinds, and leaves the history cursor untouched: the history
//! replay still visits every entry later and the apply step is idempotent per record version.

use std::time::{Duration, Instant};

use super::*;
use crate::anywhere::account_sync::Category;

/// The service clamps `limit` to 500 (its default, and what history paging asks for, is 100).
const ACCOUNT_PAGE: usize = 500;

/// Record kinds account sync uses, from the categories rather than a second list.
fn account_kinds() -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = Category::ALL
        .into_iter()
        .flat_map(|category| category.record_kinds().iter().copied())
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

/// Whether the walk should download this entry's object.
fn wanted(change: &Change, kinds: &[&str]) -> bool {
    kinds.contains(&change.record_kind.as_str()) && change.download_url.is_some()
}

/// Walk the feed until `budget` is spent or the head is reached. A device whose history cursor is
/// already at the head records that and never walks again.
pub(super) async fn run(
    store: &Store,
    state_store: &StateStore,
    http: &reqwest::Client,
    service_url: &str,
    access_token: &str,
    budget: Duration,
) -> Result<()> {
    if !store.account_pass()?.decided {
        let history = store.sync_download_cursor()?;
        let probe = fetch_feed(http, service_url, access_token, history, 1).await?;
        store.decide_account_pass(history, probe.changes.is_empty())?;
    }
    let kinds = account_kinds();
    let started = Instant::now();
    loop {
        let pass = store.account_pass()?;
        if !pass.catching_up() {
            return Ok(());
        }
        // Everything up to the history cursor was replayed already, so never walk behind it.
        let from = pass.cursor.max(store.sync_download_cursor()?);
        let feed = fetch_feed(http, service_url, access_token, from, ACCOUNT_PAGE).await?;
        let inspected = feed.changes.len();
        let wanted: Vec<Change> = feed
            .changes
            .into_iter()
            .filter(|change| wanted(change, &kinds))
            .collect();
        stage_wanted(store, state_store, http, wanted).await?;
        store.advance_account_pass(feed.next_cursor.max(from), inspected as u64)?;
        if inspected < ACCOUNT_PAGE {
            store.complete_account_pass(feed.next_cursor)?;
            return Ok(());
        }
        if started.elapsed() >= budget {
            return Ok(());
        }
    }
}

async fn stage_wanted(
    store: &Store,
    state_store: &StateStore,
    http: &reqwest::Client,
    changes: Vec<Change>,
) -> Result<()> {
    use futures::StreamExt as _;
    let cursors: Vec<i64> = changes.iter().map(|change| change.cursor).collect();
    let staged: std::collections::HashSet<i64> =
        store.staged_remote_cursors(&cursors)?.into_iter().collect();
    let mut missing = 0usize;
    let mut fetched =
        futures::stream::iter(changes.into_iter().filter(|c| !staged.contains(&c.cursor)))
            .map(|change| async move {
                let object = fetch_object(http, &change).await;
                (change, object)
            })
            .buffered(DOWNLOAD_CONCURRENCY);
    while let Some((change, object)) = fetched.next().await {
        match object? {
            Some(bytes) => {
                let record = verified_record(state_store, change, &bytes)?;
                store.stage_account_sync_record(&record)?;
            }
            None => missing += 1,
        }
    }
    if missing > 0 {
        eprintln!(
            "⚠ Forge Anywhere skipped {missing} account sync change(s) whose encrypted object no \
             longer exists in storage"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
