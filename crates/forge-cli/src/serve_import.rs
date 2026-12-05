//! `GET /api/import/scan` and `POST /api/import`: the conversations Claude Code and Codex left on
//! the machine the daemon runs on, and importing a chosen few of them as Forge sessions.
//!
//! A request names a conversation by agent and id, never by path: the daemon resolves it against
//! its own scan, so the routes cannot be turned into a read of an arbitrary file.
//!
//! The same routes carry the rest of a Claude Code migration as `config` items (hooks, auto-memory,
//! permission rules, settings, standing instructions): the scan lists each with its status and the
//! reason when it is skipped, and an import names the ids it wants.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Json, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde::{Deserialize, Serialize};

use crate::cli::commands::import::cc_migrate;
use crate::cli::commands::import_sessions::{self, Candidate, Outcome, Selection};
use crate::serve::{err_response, json_response, DaemonState};

/// One import at a time: a retry after a client timeout must wait for the first request, then find
/// its conversations already imported instead of importing them again alongside it.
static IMPORTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// More than this in one request is a mistake, not a selection.
const MAX_PICKS: usize = 500;

pub(crate) fn routes(base: &str) -> Router<Arc<DaemonState>> {
    Router::new()
        .route(&format!("{base}/api/import/scan"), get(scan))
        .route(&format!("{base}/api/import"), post(import))
}

#[derive(Serialize)]
struct ScanBody {
    items: Vec<Candidate>,
    /// Claude Code hooks, memories and settings, each new, present, native or skipped with a reason.
    config: Vec<cc_migrate::Item>,
    /// Where a conversation whose own directory is gone is opened unless the person picks another.
    fallback_cwd: String,
}

#[derive(Deserialize)]
struct ImportBody {
    #[serde(default)]
    items: Vec<Selection>,
    /// Ids of `config` items from the scan.
    #[serde(default)]
    config: Vec<String>,
    /// Replace Forge entries that differ from Claude Code's.
    #[serde(default)]
    force: bool,
    #[serde(default)]
    fallback_cwd: Option<String>,
}

#[derive(Serialize)]
struct ImportReply {
    results: Vec<Outcome>,
    config_results: Vec<cc_migrate::Outcome>,
    imported: usize,
    skipped: usize,
    failed: usize,
}

fn home_or(state: &DaemonState) -> String {
    forge_config::home_dir().map_or_else(|| state.default_cwd.clone(), |h| h.display().to_string())
}

async fn scan(State(state): State<Arc<DaemonState>>) -> Response {
    let store = state.store.clone();
    let fallback_cwd = home_or(&state);
    let project = PathBuf::from(&state.default_cwd);
    let scanned = tokio::task::spawn_blocking(move || {
        let config = cc_migrate::Ctx::live(Some(&store), Some(project), false)
            .map(|ctx| cc_migrate::build_plan(&ctx))
            .unwrap_or_default();
        (import_sessions::scan(Some(&store)), config)
    })
    .await;
    match scanned {
        Ok((items, config)) => json_response(&ScanBody {
            items,
            config,
            fallback_cwd,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn import(State(state): State<Arc<DaemonState>>, Json(body): Json<ImportBody>) -> Response {
    if body.items.len() > MAX_PICKS
        || body.config.len() > MAX_PICKS
        || body.items.is_empty() && body.config.is_empty()
    {
        return err_response(
            StatusCode::BAD_REQUEST,
            &format!("select between 1 and {MAX_PICKS} conversations or settings"),
        );
    }
    let fallback = body
        .fallback_cwd
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(PathBuf::from);
    if let Some(dir) = &fallback {
        if !dir.is_dir() {
            return err_response(
                StatusCode::BAD_REQUEST,
                &format!("{} is not a directory on this machine", dir.display()),
            );
        }
    }
    let _single_flight = IMPORTING.lock().await;
    let store = state.store.clone();
    let mode = import_sessions::default_mode();
    let project = PathBuf::from(&state.default_cwd);
    let config_ids: std::collections::HashSet<String> = body.config.into_iter().collect();
    let force = body.force;
    let results = tokio::task::spawn_blocking(move || {
        let sessions = if body.items.is_empty() {
            Vec::new()
        } else {
            import_sessions::import_selected(&store, &body.items, fallback.as_deref(), &mode)
        };
        let config = if config_ids.is_empty() {
            Vec::new()
        } else {
            match cc_migrate::Ctx::live(Some(&store), Some(project), force) {
                Some(ctx) => {
                    let plan = cc_migrate::build_plan(&ctx);
                    cc_migrate::apply(&ctx, &plan, Some(&config_ids))
                }
                None => Vec::new(),
            }
        };
        (sessions, config)
    })
    .await;
    match results {
        Ok((results, config_results)) => {
            let failed = results.iter().filter(|r| r.error.is_some()).count();
            let skipped = results.iter().filter(|r| r.skipped).count();
            json_response(&ImportReply {
                config_results,
                imported: results.len() - failed - skipped,
                skipped,
                failed,
                results,
            })
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}
