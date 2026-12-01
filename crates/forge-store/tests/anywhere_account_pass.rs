//! The account-first pass stages account records ahead of the history cursor. Replaying the same
//! feed through the ordinary history path afterwards must change nothing.

use forge_store::{RemoteSyncRecord, Store};
use sha2::{Digest, Sha256};

const SENDER: [u8; 16] = [0x70; 16];
const ME: [u8; 16] = [0x80; 16];

fn portable(cursor: i64, stable_id: &str, clock: u64, payload: &[u8]) -> RemoteSyncRecord {
    RemoteSyncRecord {
        cursor,
        sender_device_id: SENDER,
        record_kind: "user_setting".into(),
        stable_id: stable_id.into(),
        operation: if payload.is_empty() {
            "tombstone"
        } else {
            "upsert"
        }
        .into(),
        revision: clock,
        logical_clock: clock,
        base_hash: None,
        content_hash: Sha256::digest(payload).into(),
        payload: payload.to_vec(),
    }
}

fn apply_all(store: &Store) {
    while store
        .apply_staged_portable_records(ME, 10)
        .expect("apply")
        .inspected
        > 0
    {}
}

fn live(store: &Store, id: &str) -> Option<Vec<u8>> {
    store
        .portable_sync_record("user_setting", id)
        .expect("read")
        .filter(|record| !record.deleted)
        .map(|record| record.payload)
}

fn row_count(store: &Store) -> i64 {
    store
        .staged_remote_cursors(&(1..=100).collect::<Vec<_>>())
        .expect("staged")
        .len() as i64
}

#[test]
fn account_staging_does_not_move_the_history_cursor() {
    let store = Store::open_in_memory().expect("store");
    assert!(store
        .stage_account_sync_record(&portable(50, "a", 1, b"one"))
        .expect("stage"));
    assert_eq!(store.sync_download_cursor().expect("cursor"), 0);
    assert_eq!(store.staged_remote_cursors(&[50, 51]).unwrap(), vec![50]);
}

#[test]
fn a_record_behind_the_history_cursor_is_not_staged_again() {
    let store = Store::open_in_memory().expect("store");
    store.advance_sync_download_cursor(10).expect("advance");
    assert!(!store
        .stage_account_sync_record(&portable(5, "a", 1, b"one"))
        .expect("stage"));
    assert_eq!(row_count(&store), 0);
}

#[test]
fn staging_the_same_change_twice_neither_duplicates_nor_conflicts() {
    let store = Store::open_in_memory().expect("store");
    let record = portable(40, "a", 1, b"one");
    store.stage_account_sync_record(&record).expect("account");
    store
        .stage_account_sync_record(&record)
        .expect("account again");
    store
        .stage_remote_sync_record(&record)
        .expect("history later");
    assert_eq!(row_count(&store), 1);
    assert_eq!(store.sync_download_cursor().unwrap(), 40);
    apply_all(&store);
    assert_eq!(live(&store, "a").as_deref(), Some(&b"one"[..]));
}

#[test]
fn history_replay_after_the_account_pass_does_not_regress_to_an_older_revision() {
    let store = Store::open_in_memory().expect("store");
    // Feed order: revision 1 at cursor 10, revision 2 at cursor 20. The account pass stages both
    // and applies them; staging is then pruned the way the sync loop prunes it.
    store
        .stage_account_sync_record(&portable(10, "a", 1, b"old"))
        .unwrap();
    store
        .stage_account_sync_record(&portable(20, "a", 2, b"new"))
        .unwrap();
    apply_all(&store);
    assert_eq!(live(&store, "a").as_deref(), Some(&b"new"[..]));
    store.prune_terminal_sync_rows(100).expect("prune");
    assert_eq!(row_count(&store), 0);

    // The ordinary replay now walks the feed from cursor 0 and re-stages the older revision first.
    store
        .stage_remote_sync_record(&portable(10, "a", 1, b"old"))
        .unwrap();
    apply_all(&store);
    assert_eq!(
        live(&store, "a").as_deref(),
        Some(&b"new"[..]),
        "an older revision replayed after a newer one must be superseded"
    );
    store
        .stage_remote_sync_record(&portable(20, "a", 2, b"new"))
        .unwrap();
    apply_all(&store);
    assert_eq!(live(&store, "a").as_deref(), Some(&b"new"[..]));
}

#[test]
fn history_replay_does_not_resurrect_a_tombstoned_record() {
    let store = Store::open_in_memory().expect("store");
    store
        .stage_account_sync_record(&portable(10, "a", 1, b"here"))
        .unwrap();
    store
        .stage_account_sync_record(&portable(20, "a", 2, b""))
        .unwrap();
    apply_all(&store);
    assert!(live(&store, "a").is_none());
    assert!(
        store
            .portable_sync_record("user_setting", "a")
            .unwrap()
            .expect("tombstone is kept")
            .deleted
    );
    store.prune_terminal_sync_rows(100).unwrap();

    store
        .stage_remote_sync_record(&portable(10, "a", 1, b"here"))
        .unwrap();
    apply_all(&store);
    assert!(
        live(&store, "a").is_none(),
        "the replayed upsert is older than the tombstone and must not bring the record back"
    );
    store
        .stage_remote_sync_record(&portable(20, "a", 2, b""))
        .unwrap();
    apply_all(&store);
    assert!(live(&store, "a").is_none());
}

#[test]
fn a_later_upsert_after_a_tombstone_still_wins() {
    let store = Store::open_in_memory().expect("store");
    store
        .stage_account_sync_record(&portable(10, "a", 1, b""))
        .unwrap();
    apply_all(&store);
    store
        .stage_account_sync_record(&portable(20, "a", 2, b"again"))
        .unwrap();
    apply_all(&store);
    assert_eq!(live(&store, "a").as_deref(), Some(&b"again"[..]));
}

#[test]
fn replaying_an_already_applied_version_is_a_noop_with_staging_kept_or_pruned() {
    let store = Store::open_in_memory().expect("store");
    let record = portable(30, "a", 3, b"three");
    store.stage_account_sync_record(&record).unwrap();
    apply_all(&store);
    // Staging kept: the history path finds the row, stages nothing new and does not re-apply.
    store.stage_remote_sync_record(&record).unwrap();
    assert_eq!(store.unapplied_account_records().unwrap(), 0);
    // Staging pruned (a fresh replay from cursor 0): the row is staged again and apply
    // supersedes it.
    let store = Store::open_in_memory().expect("store");
    store.stage_account_sync_record(&record).unwrap();
    apply_all(&store);
    store.prune_terminal_sync_rows(100).unwrap();
    store.stage_remote_sync_record(&record).unwrap();
    assert_eq!(store.unapplied_account_records().unwrap(), 1);
    let summary = store.apply_staged_portable_records(ME, 10).unwrap();
    assert_eq!(
        (summary.applied, summary.superseded, summary.conflicts),
        (0, 1, 0)
    );
    assert_eq!(live(&store, "a").as_deref(), Some(&b"three"[..]));
}

#[test]
fn account_pass_state_persists_and_only_moves_forward() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("forge.db");
    {
        let store = Store::open(&path).expect("open");
        assert!(!store.account_pass().unwrap().decided);
        store.decide_account_pass(7, false).unwrap();
        store.decide_account_pass(999, true).unwrap();
        store.advance_account_pass(300, 250).unwrap();
        store.advance_account_pass(100, 5).unwrap();
    }
    let store = Store::open(&path).expect("reopen");
    let pass = store.account_pass().unwrap();
    assert!(pass.catching_up());
    assert_eq!(
        (pass.cursor, pass.checked),
        (300, 255),
        "seeded from history, never rewound"
    );
    store.complete_account_pass(400).unwrap();
    store.decide_account_pass(0, false).unwrap();
    assert!(!store.account_pass().unwrap().catching_up());
    assert!(store.account_pass().unwrap().complete);
}

#[test]
fn a_caught_up_device_is_decided_complete_and_never_catches_up() {
    let store = Store::open_in_memory().expect("store");
    store.decide_account_pass(500, true).unwrap();
    let pass = store.account_pass().unwrap();
    assert!(pass.decided && pass.complete && !pass.catching_up());
    assert_eq!(pass.cursor, 500);
}

#[test]
fn opening_the_store_writes_no_account_pass_row() {
    let store = Store::open_in_memory().expect("store");
    assert_eq!(store.account_pass().unwrap(), Default::default());
}
