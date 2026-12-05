//! The account-first pass against a stand-in feed that answers like the service: ordered entries,
//! `limit` clamped to 500, presigned-style download urls, and real sealed objects.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use super::*;

const DEVICE: [u8; 16] = [0x22; 16];

#[derive(Clone, Default)]
struct Fake {
    changes: Arc<Vec<Value>>,
    objects: Arc<Vec<Vec<u8>>>,
    requests: Arc<Mutex<Vec<(i64, usize)>>>,
    hits: Arc<Mutex<Vec<i64>>>,
}

#[derive(serde::Deserialize)]
struct Q {
    cursor: i64,
    limit: usize,
}

async fn feed(State(fake): State<Fake>, Query(q): Query<Q>) -> Json<Value> {
    fake.requests.lock().unwrap().push((q.cursor, q.limit));
    let rows: Vec<Value> = fake
        .changes
        .iter()
        .filter(|c| c["cursor"].as_i64().unwrap() > q.cursor)
        .take(q.limit.clamp(1, 500))
        .cloned()
        .collect();
    let next = rows.last().map_or_else(
        || {
            fake.changes
                .last()
                .map_or(q.cursor, |c| c["cursor"].as_i64().unwrap().max(q.cursor))
        },
        |c| c["cursor"].as_i64().unwrap(),
    );
    Json(json!({"version":1,"changes":rows,"next_cursor":next}))
}

async fn object(State(fake): State<Fake>, Path(cursor): Path<i64>) -> Vec<u8> {
    fake.hits.lock().unwrap().push(cursor);
    fake.objects[(cursor - 1) as usize].clone()
}

struct Rig {
    fake: Fake,
    url: String,
    http: reqwest::Client,
    state_store: StateStore,
    _dir: tempfile::TempDir,
}

/// `entries`: (record_kind, stable_id, clock, payload); an empty payload is a tombstone. Cursors
/// are 1-based positions.
async fn rig(entries: &[(&str, &str, u64, &[u8])]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let state_store = StateStore {
        path: dir.path().join("anywhere/state.json"),
    };
    state_store
        .save(&LocalState {
            version: crate::anywhere::STATE_VERSION,
            account_id: Some(hex::encode([0x11; 16])),
            device_id: Some(hex::encode(DEVICE)),
            signing_private_key: Some(URL_SAFE_NO_PAD.encode([0x33; 32])),
            account_data_key: Some(URL_SAFE_NO_PAD.encode([0x44; 32])),
            key_epoch: Some(1),
            ..LocalState::default()
        })
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let author = Store::open_in_memory().unwrap();
    author.set_sync_journal_enabled(true).unwrap();
    let signing_public_key = URL_SAFE_NO_PAD.encode(
        SigningKey::from_bytes(&[0x33; 32])
            .verifying_key()
            .to_bytes(),
    );
    let mut changes = Vec::new();
    let mut objects = Vec::new();
    for (index, (kind, id, clock, payload)) in entries.iter().enumerate() {
        let cursor = index as i64 + 1;
        // The author's clock is its own; the feed carries the clock the test names.
        let body = (!payload.is_empty()).then_some(*payload);
        author
            .write_portable_sync_record(DEVICE, kind, id, body)
            .unwrap();
        let entry = author.pending_sync_journal(1).unwrap().remove(0);
        let prepared = prepare_envelope(&author, &state_store, &entry).unwrap();
        author.mark_sync_journal_uploaded(&[entry.id], 1).unwrap();
        let _ = clock;
        changes.push(json!({
            "cursor": cursor,
            "device_id": hex::encode(DEVICE),
            "signing_public_key": signing_public_key,
            "record_kind": entry.record_kind,
            "stable_id": entry.stable_id,
            "revision": entry.revision,
            "logical_clock": entry.logical_clock,
            "operation": entry.operation,
            "base_hash": null,
            "content_hash": URL_SAFE_NO_PAD.encode(&entry.content_hash),
            "ciphertext_bytes": prepared.envelope.len(),
            "ciphertext_sha256": URL_SAFE_NO_PAD.encode(prepared.ciphertext_sha256),
            "download_url": format!("{url}/obj/{cursor}"),
        }));
        objects.push(prepared.envelope);
    }
    let fake = Fake {
        changes: Arc::new(changes),
        objects: Arc::new(objects),
        ..Fake::default()
    };
    let app = Router::new()
        .route("/v1/sync/changes", get(feed))
        .route("/obj/{cursor}", get(object))
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Rig {
        fake,
        url,
        http: reqwest::Client::new(),
        state_store,
        _dir: dir,
    }
}

impl Rig {
    async fn pass(&self, store: &Store, budget: Duration) -> Result<()> {
        run(
            store,
            &self.state_store,
            &self.http,
            &self.url,
            "token",
            budget,
        )
        .await
    }
    fn hits(&self) -> Vec<i64> {
        let mut hits = self.fake.hits.lock().unwrap().clone();
        hits.sort_unstable();
        hits
    }
    fn requests(&self) -> Vec<(i64, usize)> {
        self.fake.requests.lock().unwrap().clone()
    }
}

/// 1,100 entries: filler `workflow` history, with account records at 300, 700, 701 and 1000.
fn long_feed() -> Vec<(&'static str, &'static str, u64, &'static [u8])> {
    let mut entries: Vec<(&str, &str, u64, &[u8])> = (0..1100)
        .map(|_| ("workflow", "wf", 1, &b"{}"[..]))
        .collect();
    entries[299] = ("user_setting", "key-a", 1, b"old");
    entries[699] = ("user_setting", "key-a", 2, b"new");
    entries[700] = ("skill", "skill-s", 1, b"s");
    entries[999] = ("user_setting", "key-b", 1, b"");
    entries
}

const ACCOUNT_CURSORS: [i64; 4] = [300, 700, 701, 1000];

#[tokio::test(flavor = "multi_thread")]
async fn a_far_behind_device_downloads_only_account_objects_and_leaves_history_alone() {
    let rig = rig(&long_feed()).await;
    let store = Store::open_in_memory().unwrap();
    rig.pass(&store, Duration::from_secs(60)).await.unwrap();

    assert_eq!(
        rig.hits(),
        ACCOUNT_CURSORS,
        "no history object may be downloaded"
    );
    assert_eq!(
        store.sync_download_cursor().unwrap(),
        0,
        "history cursor is untouched"
    );
    let pass = store.account_pass().unwrap();
    assert!(pass.complete && pass.checked == 1100);
    assert_eq!(
        store
            .staged_remote_cursors(&(1..=1100).collect::<Vec<_>>())
            .unwrap(),
        ACCOUNT_CURSORS
    );
    assert_eq!(
        rig.requests().iter().map(|r| r.1).collect::<Vec<_>>(),
        vec![1, 500, 500, 500],
        "one probe, then pages of 500 (the service's maximum)"
    );
    store
        .apply_staged_portable_records([0x99; 16], 100)
        .unwrap();
    let a = store
        .portable_sync_record("user_setting", "key-a")
        .unwrap()
        .unwrap();
    assert_eq!(a.payload, b"new");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_history_cursor_is_at_the_head_never_walks() {
    let rig = rig(&long_feed()).await;
    let store = Store::open_in_memory().unwrap();
    store.advance_sync_download_cursor(1100).unwrap();
    rig.pass(&store, Duration::from_secs(60)).await.unwrap();
    assert!(store.account_pass().unwrap().complete);
    assert_eq!(rig.requests(), vec![(1100, 1)], "a single probe, no walk");
    assert!(rig.hits().is_empty());
    rig.pass(&store, Duration::from_secs(60)).await.unwrap();
    assert_eq!(
        rig.requests().len(),
        1,
        "a decided device makes no further request"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_mid_replay_starts_at_its_history_cursor() {
    let rig = rig(&long_feed()).await;
    let store = Store::open_in_memory().unwrap();
    store.advance_sync_download_cursor(800).unwrap();
    rig.pass(&store, Duration::from_secs(60)).await.unwrap();
    assert_eq!(
        rig.requests()[1],
        (800, 500),
        "everything before 800 is already replayed"
    );
    assert_eq!(rig.hits(), vec![1000]);
    assert!(store.account_pass().unwrap().complete);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_walk_is_bounded_per_pass_and_resumes_from_its_persisted_cursor() {
    let rig = rig(&long_feed()).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("forge.db");
    {
        let store = Store::open(&path).unwrap();
        rig.pass(&store, Duration::ZERO).await.unwrap();
        let pass = store.account_pass().unwrap();
        assert!(pass.catching_up(), "a zero budget stops after one page");
        assert_eq!((pass.cursor, pass.checked), (500, 500));
    }
    let store = Store::open(&path).unwrap();
    rig.pass(&store, Duration::ZERO).await.unwrap();
    assert_eq!(
        store.account_pass().unwrap().cursor,
        1000,
        "restart resumes at 500, not 0"
    );
    rig.pass(&store, Duration::ZERO).await.unwrap();
    assert!(store.account_pass().unwrap().complete);
    assert_eq!(
        rig.hits(),
        ACCOUNT_CURSORS,
        "each account object is fetched once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn history_replay_after_the_account_pass_is_idempotent_and_reuses_staged_objects() {
    let rig = rig(&long_feed()).await;
    let store = Store::open_in_memory().unwrap();
    rig.pass(&store, Duration::from_secs(60)).await.unwrap();
    store
        .apply_staged_portable_records([0x99; 16], 100)
        .unwrap();
    let before = store
        .portable_sync_record("user_setting", "key-a")
        .unwrap()
        .unwrap();

    while download_changes(&store, &rig.state_store, &rig.http, &rig.url, "token")
        .await
        .unwrap()
    {}
    assert_eq!(store.sync_download_cursor().unwrap(), 1100);
    let account_hits: HashSet<i64> = rig
        .hits()
        .into_iter()
        .filter(|c| ACCOUNT_CURSORS.contains(c))
        .collect();
    assert_eq!(account_hits.len(), 4);
    assert_eq!(
        rig.hits()
            .iter()
            .filter(|c| ACCOUNT_CURSORS.contains(c))
            .count(),
        4,
        "the replay must not download an object the account pass already staged"
    );
    for _ in 0..30 {
        store
            .apply_staged_portable_records([0x99; 16], 100)
            .unwrap();
    }
    let after = store
        .portable_sync_record("user_setting", "key-a")
        .unwrap()
        .unwrap();
    assert_eq!(
        (after.payload, after.logical_clock),
        (before.payload, before.logical_clock)
    );
    assert!(
        store
            .portable_sync_record("user_setting", "key-b")
            .unwrap()
            .unwrap()
            .deleted
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn history_reaching_the_head_first_completes_the_pass() {
    let rig = rig(&long_feed()[..150]).await;
    let store = Store::open_in_memory().unwrap();
    while download_changes(&store, &rig.state_store, &rig.http, &rig.url, "token")
        .await
        .unwrap()
    {}
    let pass = store.account_pass().unwrap();
    assert!(pass.complete && !pass.catching_up());
}

#[test]
fn only_account_kinds_with_a_download_url_are_wanted() {
    let kinds = account_kinds();
    assert_eq!(kinds, vec!["agent", "command", "skill", "user_setting"]);
    let change = |kind: &str, url: Option<&str>| Change {
        cursor: 1,
        device_id: String::new(),
        signing_public_key: String::new(),
        record_kind: kind.into(),
        stable_id: String::new(),
        revision: 1,
        logical_clock: 1,
        operation: "upsert".into(),
        base_hash: None,
        content_hash: String::new(),
        ciphertext_bytes: 0,
        ciphertext_sha256: String::new(),
        download_url: url.map(str::to_owned),
    };
    assert!(wanted(&change("skill", Some("u")), &kinds));
    assert!(!wanted(&change("message", Some("u")), &kinds));
    assert!(!wanted(&change("skill", None), &kinds));
}
