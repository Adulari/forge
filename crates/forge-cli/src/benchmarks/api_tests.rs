//! The direct fetch against `/api/v2/language/models/free`: pagination, the free-tier row shape
//! (coding index always null), and the errors a retired or changed endpoint must produce.

use std::sync::Arc;

use super::ensure_tests::{http, serve};
use super::*;

fn page(n: u32, has_more: bool, rows: &str) -> String {
    format!(
        r#"{{"tier":"free","intelligence_index_version":5,"pagination":{{"page":{n},"page_size":2,"total_pages":2,"has_more":{has_more}}},"data":[{rows}]}}"#
    )
}

fn model(name: &str, intel: f64) -> String {
    format!(
        r##"{{"id":"x","name":"{name}","slug":"s","release_date":null,"model_creator":{{"id":"c","name":"C","color":"#fff"}},"evaluations":{{"artificial_analysis_intelligence_index":{intel},"artificial_analysis_coding_index":null,"artificial_analysis_agentic_index":null}},"pricing":{{"price_1m_input_tokens":1.0}}}}"##
    )
}

#[tokio::test]
async fn follows_pages_and_sends_the_key() {
    let p1 = page(
        1,
        true,
        &format!("{},{}", model("A", 50.0), model("B", 40.0)),
    );
    let p2 = page(2, false, &model("C", 30.0));
    let server = serve(Arc::new(move |req: &str| {
        if req.starts_with("GET /free?page=1 ") {
            http(200, &[], &p1)
        } else if req.starts_with("GET /free?page=2 ") {
            http(200, &[], &p2)
        } else {
            http(404, &[], "")
        }
    }))
    .await;
    let rows = fetch_api(&format!("{}/free", server.base), "k")
        .await
        .unwrap();
    let names: Vec<_> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(names, ["A", "B", "C"]);
    assert!(
        rows.iter().all(|r| r.2.is_none()),
        "free rows carry no coding index"
    );
    assert!(server
        .last("/free?page=1")
        .to_ascii_lowercase()
        .contains("x-api-key: k"));
    assert_eq!(server.hits("/free"), 2);
}

#[tokio::test]
async fn a_gone_endpoint_names_the_status() {
    let server = serve(Arc::new(|_: &str| {
        http(
            410,
            &[],
            r#"{"error":"retired, see /data-api/migrate-v2-data"}"#,
        )
    }))
    .await;
    let err = fetch_api(&format!("{}/free", server.base), "k")
        .await
        .unwrap_err();
    assert!(err.contains("410"), "{err}");
    assert!(err.contains("retired"), "{err}");
}

#[tokio::test]
async fn a_schema_without_usable_rows_is_an_error_naming_the_cause() {
    let server = serve(Arc::new(|req: &str| {
        if req.starts_with("GET /nodata") {
            http(200, &[], r#"{"results":[]}"#)
        } else {
            http(200, &[], r#"{"data":[{"name":"X","evaluations":{}}]}"#)
        }
    }))
    .await;
    let err = fetch_api(&format!("{}/nodata", server.base), "k")
        .await
        .unwrap_err();
    assert!(err.contains("no `data` array"), "{err}");
    let err = fetch_api(&format!("{}/norows", server.base), "k")
        .await
        .unwrap_err();
    assert!(err.contains("none had a name"), "{err}");
}

#[test]
fn a_feed_without_any_coding_index_is_not_partly_rated() {
    let none: Vec<Row> = vec![("A".into(), 50.0, None), ("B".into(), 40.0, None)];
    assert!(!partly_rated(&none));
    let some: Vec<Row> = vec![("A".into(), 50.0, Some(60.0)), ("B".into(), 40.0, None)];
    assert!(partly_rated(&some));
}

#[test]
fn with_no_coding_index_published_coding_comes_from_the_curve() {
    let rows: Vec<Row> = vec![("GPT-6 Sol (max)".into(), 47.5, None)];
    let b = rows_to_scores(&rows);
    let s = b.score_for("codex-oauth::gpt-6-sol").unwrap();
    assert_eq!(s.intelligence, 47.5);
    assert!((s.coding - 77.0).abs() < 0.1, "{}", s.coding);
}

#[test]
fn a_mixed_unrated_and_rated_feed_keeps_real_values_and_flags_estimates() {
    let rows: Vec<Row> = vec![("A".into(), 50.0, Some(78.0)), ("B".into(), 40.0, None)];
    let r = resolve_coding(&rows);
    assert_eq!((r[0].2, r[0].3), (78.0, false));
    assert!(r[1].3);
}

#[tokio::test]
async fn a_rate_limited_page_is_retried_after_the_advertised_wait() {
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let seen = calls.clone();
    let body = page(1, false, &model("A", 50.0));
    let server = serve(Arc::new(move |_: &str| {
        if seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
            http(
                429,
                &[("retry-after", "0")],
                r#"{"error":"Rate limit exceeded"}"#,
            )
        } else {
            http(200, &[], &body)
        }
    }))
    .await;
    let rows = fetch_api(&format!("{}/free", server.base), "k")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_persistent_rate_limit_still_surfaces_as_an_error() {
    let server = serve(Arc::new(|_: &str| {
        http(
            429,
            &[("retry-after", "0")],
            r#"{"error":"Rate limit exceeded"}"#,
        )
    }))
    .await;
    let err = fetch_api(&format!("{}/free", server.base), "k")
        .await
        .unwrap_err();
    assert!(err.contains("429"), "{err}");
    assert_eq!(server.hits("/free"), 1 + RATE_LIMIT_RETRIES as usize);
}
