use anyhow::{Context, Result};
use std::fmt::Display;
use std::sync::Arc;

use forge_config::ClassifierKind;
use forge_core::LlmRouter;
use forge_mesh::{HeuristicRouter, ModelCatalog, Router};
use forge_provider::{DispatchProvider, MockProvider, Provider};
use forge_store::Store;
use forge_types::TaskTier;

use crate::*;

pub(crate) fn cli_bridge_harness_enabled(config: &forge_config::Config) -> bool {
    config.mesh.bridge_mode == forge_config::BridgeMode::Harness
}

pub(crate) fn build_dispatch_provider(config: &forge_config::Config) -> DispatchProvider {
    DispatchProvider::new(cli_bridge_harness_enabled(config))
}

/// Resolve the classifier once at composition time. Classification must not recursively mesh-route
/// across whichever free models discovery happened to return on this launch: that made identical
/// input change tier when a different classifier answered first.
fn classifier_candidates(config: &forge_config::Config, mock: bool) -> Vec<String> {
    // Ordered backups. `groq::openai/gpt-oss-20b` and `groq::groq/compound-mini` were VERIFIED by
    // making a real classify call on 2026-08-28 ("classified by groq::openai/gpt-oss-20b as
    // trivial"), not by reading provider discovery. That distinction is the entire point of this
    // list: groq's /models still advertises `llama-3.3-70b-versatile` and `llama-3.1-8b-instant`
    // as free while both answer "does not exist or you do not have access to it", which is exactly
    // how the previous single hardcoded default died silently. Do not add an id here without
    // calling it first.
    const FALLBACKS: &[&str] = &[
        "groq::groq/compound-mini",
        "groq::openai/gpt-oss-120b",
        "cerebras::gpt-oss-120b",
    ];

    config
        .mesh
        .classifier_model
        .as_deref()
        .into_iter()
        .chain(FALLBACKS.iter().copied())
        .map(str::trim)
        .filter(|model| {
            !model.is_empty()
                && !forge_config::is_model_disabled(model, &config.mesh.disabled)
                && (mock || forge_config::has_api_key(forge_config::provider_of(model)))
                && forge_mesh::privacy::allows(config, model)
        })
        .fold(Vec::new(), |mut candidates, model| {
            if !candidates.iter().any(|candidate| candidate == model) {
                candidates.push(model.to_string());
            }
            candidates
        })
}

/// Apply the local, privacy-preserving outcome ledger to a freshly discovered catalog.  The Mesh
/// itself enforces the sample gate and score bound; keeping this transformation at composition
/// roots makes interactive runs, `forge mesh`, API requests and daemon sessions share one score.
/// Recorded bench runs (measured cost per solve) ride along for the same reason.
pub(crate) fn apply_outcome_calibration(catalog: ModelCatalog, store: &Store) -> ModelCatalog {
    forge_core::apply_local_evidence(catalog, store)
}

/// Maximum age of a cached catalog before it is considered stale and re-discovered.
const CATALOG_CACHE_MAX_AGE_SECS: u64 = 24 * 60 * 60;

/// Codex quota changes whenever the shared ChatGPT account is used outside Forge. A cached
/// reading older than this must never keep the mesh away from Codex; the live OAuth probe below
/// refreshes it before routing whenever possible.
pub(crate) const CODEX_QUOTA_MAX_AGE_SECS: i64 = forge_types::CODEX_QUOTA_FRESHNESS_SECS;

mod codex_quota;
pub(crate) use codex_quota::refresh_codex_quota;

mod opencode_go_quota;
pub(crate) use opencode_go_quota::{refresh_opencode_go_quota, OPENCODE_GO_PROVIDER};

mod kimi_quota;

/// Refresh every subscription whose windows are observable only by polling (OpenCode Go, Kimi
/// Code). Each refresher carries its own freshness gate and no-key early return, so callers on the
/// routing path pay at most one plain GET per provider every few minutes.
pub(crate) async fn refresh_polled_quotas(store: &forge_store::Store) {
    // A provider the user disabled must not be polled with its key.
    let go_disabled = super::load_config().is_ok_and(|config| {
        forge_config::is_model_disabled(
            &format!("{OPENCODE_GO_PROVIDER}::any"),
            &config.mesh.disabled,
        )
    });
    if !go_disabled {
        refresh_opencode_go_quota(store).await;
    }
    kimi_quota::refresh_kimi_quota(store).await;
}

mod discovery;
mod watch;
pub(crate) use discovery::pricing_with_fetched_rates;
pub(crate) use discovery::publish_live;
pub(crate) use discovery::{
    discover_catalog, discover_catalog_with_status, first_run_discovery, invalidate_catalog_cache,
    live_catalog, load_cached_catalog, load_cached_catalog_aged, read_cached_catalog, save_catalog,
    spawn_catalog_refresh, startup_refresh_due, DiscoveryStatusKind, ProviderDiscoveryStatus,
};
pub(crate) use watch::{
    follow_catalog, refresh_catalog_now, reload_providers, spawn_catalog_watch,
};

fn print_discovery_statuses(statuses: &[ProviderDiscoveryStatus]) {
    if statuses.is_empty() {
        return;
    }
    println!("provider discovery:");
    for status in statuses {
        println!("{}", discovery_status_line(status));
    }
    println!();
}

fn discovery_status_line(status: &ProviderDiscoveryStatus) -> String {
    match status.kind {
        DiscoveryStatusKind::Discovered => match status.detail.as_deref() {
            Some(detail) => format!("  ✓ {:<18} {detail}", status.provider),
            None => format!("  ✓ {:<18} {} model(s)", status.provider, status.models),
        },
        DiscoveryStatusKind::Unsupported => format!(
            "  · {:<18} skipped ({})",
            status.provider,
            status.detail.as_deref().unwrap_or("not listable")
        ),
        DiscoveryStatusKind::Failed if discovery::key_rejection(status).is_some() => {
            let (kind, reason) = discovery::key_rejection(status)
                .unwrap_or((forge_provider::KeyFailure::Rejected, String::new()));
            format!(
                "  ✗ {:<18} {}: {reason} (`forge auth {}` to replace)",
                status.provider,
                kind.headline(),
                status.provider
            )
        }
        DiscoveryStatusKind::Failed => format!(
            "  ⚠ {:<18} discovery failed: {}",
            status.provider,
            status.detail.as_deref().unwrap_or("unknown error")
        ),
        DiscoveryStatusKind::TimedOut => format!(
            "  ⚠ {:<18} discovery timed out ({})",
            status.provider,
            status.detail.as_deref().unwrap_or("budget exceeded")
        ),
    }
}

/// The model id `--mock` sessions route to.
const MOCK_MODEL: &str = "mock::mock";

pub(crate) fn build_provider_and_router(
    config: &forge_config::Config,
    mock: bool,
    pin: Option<String>,
    catalog: Option<forge_mesh::ModelCatalog>,
    context_windows: std::collections::HashMap<String, u32>,
    // Per-repo routing boosts learned from past `/duel` outcomes (docs/features/duel.md). Callers
    // with no store (e.g. `mcp_serve`) pass an empty map — this is a pure no-op then.
    repo_boosts: std::collections::HashMap<String, f64>,
) -> (Arc<dyn Provider>, Arc<dyn Router>) {
    let provider: Arc<dyn Provider> = if mock {
        Arc::new(MockProvider)
    } else {
        Arc::new(
            build_dispatch_provider(config)
                .with_max_output_tokens(config.mesh.effective_max_output_tokens()),
        )
    };
    // Callers without a Session (mcp-serve's auto-classifier) use this provider directly.
    let provider = forge_core::zero_retention::guard(provider, config);
    // The offline provider answers whatever it is asked, so there is no model to choose: pin a
    // stand-in. Left to the mesh, `--mock` routed to the user's real default (`claude-cli`),
    // printed the CLI-bridge terms notice and spent calls on an LLM tier classifier.
    let pin = if mock {
        pin.or(Some(MOCK_MODEL.to_string()))
    } else {
        pin
    };
    let mut heuristic = HeuristicRouter::new(config.clone())
        .with_pricing(pricing_with_fetched_rates(config))
        .with_live_catalog(live_catalog())
        .with_pin(pin)
        .with_context_windows(context_windows)
        .with_repo_boosts(repo_boosts);
    if let Some(cat) = catalog {
        heuristic = heuristic.with_catalog(cat);
    } else if !mock && config.mesh.auto_discover {
        heuristic = heuristic.with_seed_only_catalog();
    }
    let router: Arc<dyn Router> = if !mock
        && matches!(
            config.mesh.classifier,
            ClassifierKind::Llm | ClassifierKind::Hybrid
        ) {
        // A cheap model labels every unhinted tier; the deterministic router only performs
        // pin/budget/cost-aware model selection. Heuristic tier classification is reserved for
        // the final availability fallback after every LLM candidate fails.
        // classification needs no tools/harness; cap output (one tier word) so a free
        // classifier model isn't 402'd on a huge default max-token request.
        let classify_provider: Arc<dyn Provider> = Arc::new(
            DispatchProvider::new(false)
                .with_max_output_tokens(config.mesh.effective_max_output_tokens()),
        );
        let classify_provider = forge_core::zero_retention::guard(classify_provider, config);
        Arc::new(LlmRouter::new(
            classify_provider,
            classifier_candidates(config, false),
            heuristic,
        ))
    } else {
        Arc::new(heuristic)
    };
    (provider, router)
}

/// Build a session around a caller-provided presenter, wiring all subsystems.
/// Discover the models the user can actually use, as a [`forge_mesh::ModelCatalog`] for
/// auto-discovery routing: query each provider that has a key (plus keyless local `ollama`) for
/// its model list, with a short per-provider timeout, and skip any that error. Providers are
/// probed concurrently so startup pays the slowest single provider's budget, not their sum.
/// Discover one provider's listable models, honoring its timeout `budget` and logging failures with
/// the right severity. Returns an empty Vec on any skip/failure/timeout so the caller can flatten
/// concurrently. A KEYED provider failing/timing out means the user configured a key but its models
/// silently vanish from routing (the mesh falls back to built-in defaults) — make that LOUD. Keyless
/// `ollama` failing just means it isn't running: debug.
/// `forge models [--probe]`: discover the usable models + show the mesh's capability-ranked pick
/// per tier. With `--probe`, also ping each model and persist health (the user-driven rescan).
pub(crate) async fn models(
    probe: bool,
    probe_all: bool,
    clear: bool,
    disable: Option<String>,
    enable: Option<String>,
    list_disabled: bool,
) -> Result<()> {
    if list_disabled {
        let disabled = forge_config::load()?.mesh.disabled;
        if disabled.is_empty() {
            println!("nothing is disabled");
        }
        for entry in &disabled {
            let kind = if entry.contains("::") {
                "model"
            } else {
                "provider"
            };
            println!("{entry}  ({kind})");
        }
        return Ok(());
    }
    if let Some(entry) = disable.as_deref().or(enable.as_deref()) {
        // Both at once is a contradiction rather than a precedence question, so refuse instead of
        // silently honouring one.
        if disable.is_some() && enable.is_some() {
            anyhow::bail!("--disable and --enable are mutually exclusive");
        }
        let disabled = disable.is_some();
        let changed =
            forge_config::set_model_disabled(forge_config::ConfigScope::User, entry, disabled)
                .context("updating mesh.disabled")?;
        let state = if disabled { "disabled" } else { "enabled" };
        if changed {
            let effect = if disabled {
                "the mesh will stop routing to it from the next discovery"
            } else {
                "the mesh can route to it again from the next discovery"
            };
            println!("{entry} {state} — {effect}");
            if disabled {
                println!(
                    "the credential is untouched; re-enable with `forge models --enable {entry}`"
                );
            }
        } else {
            println!("{entry} was already {state}; nothing to change");
        }
        return Ok(());
    }
    if clear {
        let store = open_store()?;
        let n = store
            .clear_all_model_health()
            .context("clearing model benches")?;
        println!("cleared {n} model bench(es) — the mesh will reconsider every model");
        return Ok(());
    }
    forge_config::inject_provider_keys();
    report_secret_backend();
    let config = super::load_config()?;
    let (cat, statuses) = discover_catalog_with_status(&config).await;
    print_discovery_statuses(&statuses);
    if cat.is_empty() {
        println!(
            "no models discovered — set a provider key (`forge auth <provider>`) or run ollama"
        );
        return Ok(());
    }
    // An explicit `forge models` runs with the user's full key environment — persist what it
    // found so the daemon's /api/models (which serves this cache) reflects it immediately.
    // When every provider that was asked answered, a smaller catalog is the truth (a provider was
    // disabled or its key removed), not degraded discovery: skip the clobber guard.
    if statuses.iter().all(|s| {
        matches!(
            s.kind,
            DiscoveryStatusKind::Discovered | DiscoveryStatusKind::Unsupported
        )
    }) {
        discovery::write_catalog(&cat);
    } else {
        save_catalog(&cat);
    }
    let store = open_store()?;

    if probe {
        // Default: only re-probe the benched/excluded models (cheap — that's the whole point of a
        // recheck). `--all` pings every discovered model (costs real money on paid providers).
        let targets: Vec<String> = if probe_all {
            cat.models().to_vec()
        } else {
            let benched =
                forge_core::readiness::ProviderReadiness::snapshot(&config, &store).health;
            cat.models()
                .iter()
                .filter(|m| benched.is_benched(m))
                .cloned()
                .collect()
        };
        if targets.is_empty() {
            println!(
                "no benched models to recheck — all {} discovered models are healthy. \
                 Use `--probe --all` to force a full re-ping.",
                cat.models().len()
            );
        } else {
            if !probe_all {
                println!("rechecking {} benched model(s)…", targets.len());
            }
            probe_models(&targets, &config, &store).await?;
        }
        println!();
    }

    let pricing = discovery::pricing_with_fetched_rates(&config);
    // Subscription windows are what decides whether a listed model can actually be used right
    // now; OpenCode Go and Kimi Code only publish their windows through a poll.
    refresh_polled_quotas(&store).await;
    let subscription_windows = store.subscription_windows().unwrap_or_default();
    let benched = forge_core::readiness::ProviderReadiness::snapshot(&config, &store).health;
    let s = cat.stats(&pricing);
    println!(
        "{} models · {} frontier · {} free · {} subscription · {} paid · {} providers\n",
        s.total, s.frontier, s.free, s.subscription, s.paid, s.providers
    );
    let reach = presentation::reachability(cat.models(), forge_mesh::pin_is_dispatchable);
    if let Some(warning) = reach.warning() {
        println!("{warning}\n");
    }
    for g in cat.by_provider(&pricing) {
        println!("{} ({} models)", g.provider, g.total());
        for window in subscription_windows
            .iter()
            .filter(|window| window.provider == g.provider)
        {
            let Some(fraction) = window.fraction else {
                continue;
            };
            println!(
                "  quota {:<10} {:>4.0}% used{}",
                window.window_kind,
                fraction * 100.0,
                window
                    .resets_at
                    .map(|resets_at| format!(
                        " · resets {}",
                        crate::timefmt::utc(resets_at, "%Y-%m-%d %H:%M UTC").unwrap_or_default()
                    ))
                    .unwrap_or_default(),
            );
        }
        for m in &g.models {
            let name = if m.name.is_empty() {
                "(default)"
            } else {
                m.name.as_str()
            };
            let mut tags: Vec<String> = Vec::new();
            if m.subscription {
                tags.push("subscription".into());
            }
            if m.frontier {
                tags.push("frontier".into());
            }
            if m.free {
                tags.push("free".into());
            }
            if m.cost > f64::EPSILON {
                tags.push(format!("paid ~${:.4}/turn", m.cost));
            } else if m.paid {
                tags.push("paid".into());
            }
            if benched.is_benched(&m.id) {
                tags.push("benched".into());
            }
            if !forge_mesh::pin_is_dispatchable(&m.id) {
                tags.push("no key".into());
            }
            // A provider-published display name (Kimi Code's `kimi-for-coding` → "K2.8 Preview")
            // shown beside the routing id, so opaque plan-slot ids say which model they are. Only
            // when it adds information — skipped when it just restates the id.
            let display = cat
                .display_name(&m.id)
                .filter(|d| !d.eq_ignore_ascii_case(name))
                .map(|d| format!("  [{d}]"))
                .unwrap_or_default();
            println!("  {name:<30} {}{display}", tags.join(" · "));
        }
    }
    println!("\nmesh auto-pick per tier:");
    for tier in [TaskTier::Trivial, TaskTier::Standard, TaskTier::Complex] {
        // Mirror routing: skip benched models so the shown pick is the one the mesh would
        // actually use right now (docs/features/mesh-routing.md).
        let pick = cat
            .ranked_for(tier, &pricing, 5)
            .into_iter()
            .find(|m| !benched.is_benched(m))
            .unwrap_or_else(|| "—".into());
        // The ranking ignores credentials, so on a keyless install the "pick" is a model the
        // mesh cannot actually route to; say so rather than implying the tier is ready.
        let note = if pick != "—" && !forge_mesh::pin_is_dispatchable(&pick) {
            format!(
                "  (not callable — no key for {})",
                forge_config::provider_of(&pick)
            )
        } else {
            String::new()
        };
        println!("  {:<9} {pick}{note}", tier.as_str());
    }
    if !probe {
        println!(
            "\ntip: `forge models --probe` rechecks only the benched models (cheap); \
             add `--all` to re-ping every model (costs money on paid providers)."
        );
    }
    Ok(())
}

/// `forge models --report`: the per-model report card, from local counts only (no discovery, no
/// network). Benchmark scores come from the cached catalog when there is one.
pub(crate) fn model_report_cmd(repo: Option<String>, days: u32, json: bool) -> Result<()> {
    let repo = repo
        // A repo that no longer exists on disk can still have history, so fall back to the text.
        .map(|path| {
            std::fs::canonicalize(&path).map_or(path, |p| p.to_string_lossy().into_owned())
        });
    let catalog = load_cached_catalog_aged().map(|(catalog, _, _)| catalog);
    let store = open_store()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let report = crate::model_report::build(
        &store,
        &|model| catalog.as_ref().and_then(|c| c.benchmark_for(model)),
        days,
        repo.as_deref(),
        now,
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", crate::model_report::render(&report));
    }
    Ok(())
}

/// `forge benchmarks [--refresh]` — show measured model scores + catalog coverage (ADR-0011).
pub(crate) async fn benchmarks_cmd(
    refresh: bool,
    export_mirror: Option<std::path::PathBuf>,
    previous: Option<std::path::PathBuf>,
    allow_shrink: bool,
) -> Result<()> {
    if let Some(path) = export_mirror {
        return benchmarks::export_mirror(&path, previous.as_deref(), allow_shrink).await;
    }
    forge_config::inject_provider_keys();
    let config = super::load_config()?;
    if !config.mesh.benchmark_ranking {
        println!("benchmark ranking is disabled (`mesh.benchmark_ranking = false`).");
        return Ok(());
    }
    let cat = if refresh {
        discover_catalog(&config).await
    } else {
        cached_or_discovered_catalog(&config).await
    };
    let models = cat.models().to_vec();
    let scores = benchmarks::ensure(&config, &models, refresh).await;
    let Some(scores) = scores.filter(|s| !s.is_empty()) else {
        println!(
            "no benchmark data available (the mirror was unreachable and no snapshot loaded). \
             Set a free Artificial Analysis key to rank on real performance directly:\n  \
             export ARTIFICIALANALYSIS_API_KEY=…   (or `forge auth artificialanalysis`)\n\
             then `forge benchmarks --refresh`. Until then the mesh ranks on the family heuristic."
        );
        return Ok(());
    };
    let (covered, total) = cat.benchmark_coverage();
    println!(
        "{} models scored · {covered}/{total} catalog models matched",
        scores.len()
    );
    println!("{}", benchmarks::ATTRIBUTION_LINE);
    if let Some(line) = benchmarks::provenance_line() {
        println!("{line}");
    }
    println!();
    let mut rows: Vec<(String, Option<forge_mesh::BenchScore>)> = cat
        .models()
        .iter()
        .filter(|m| forge_mesh::catalog::is_routable(m))
        .map(|m| (m.clone(), scores.score_for(m)))
        .collect();
    // Scored first (by intelligence desc), then the unmatched (heuristic fallback).
    rows.sort_by(|a, b| match (a.1, b.1) {
        (Some(x), Some(y)) => y.intelligence.total_cmp(&x.intelligence),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.0.cmp(&b.0),
    });
    for (id, score) in rows {
        match score {
            Some(s) => println!(
                "  {:<40} intelligence {:>5.1}  coding {:>5.1}",
                id, s.intelligence, s.coding
            ),
            None => println!("  {:<40} —  (heuristic fallback)", id),
        }
    }
    Ok(())
}

/// `forge mesh [PROMPT]` — explain how the mesh routes. With a prompt: the full decision trace.
/// Without one: the per-tier picks + subscription-quota overview. The non-interactive sibling of
/// the `/mesh` TUI inspector; both read the same [`forge_mesh::RoutingExplanation`] engine.
#[derive(Debug)]
struct MeshSmokeRow {
    tier: TaskTier,
    model: String,
    fallbacks: usize,
    viable: bool,
    detail: String,
}

/// Exercise the real mesh-selection path for every task tier without dispatching a model. This is
/// deliberately safe to run often: discovery/quota freshness happen in the caller, but these
/// routes are local and classifier-free because each tier is explicitly hinted.
async fn mesh_smoke_rows(
    router: &HeuristicRouter,
    budget: forge_mesh::BudgetState,
    health: &forge_types::ModelHealth,
    quota: &forge_types::SubscriptionQuota,
) -> Vec<MeshSmokeRow> {
    let project = forge_types::ProjectContext::default();
    let cases = [
        (TaskTier::Trivial, "fix a typo"),
        (TaskTier::Standard, "add a small endpoint with tests"),
        (
            TaskTier::Complex,
            "design and prove a safe concurrent refactor across modules",
        ),
    ];
    let mut rows = Vec::with_capacity(cases.len());
    for (tier, prompt) in cases {
        let decision = router
            .route_hinted(
                prompt,
                false,
                budget,
                health,
                quota,
                Some(tier),
                None,
                &project,
            )
            .await;
        let viable = decision.model != "unknown"
            && !decision.unroutable
            && !decision.rationale.contains("no usable key");
        rows.push(MeshSmokeRow {
            tier,
            model: decision.model,
            fallbacks: decision.fallbacks.len(),
            viable,
            detail: decision.rationale,
        });
    }
    rows
}

fn print_mesh_smoke(rows: &[MeshSmokeRow], json: bool) {
    if json {
        let rows: Vec<_> = rows
            .iter()
            .map(|row| {
                serde_json::json!({
                    "tier": row.tier.as_str(),
                    "model": row.model,
                    "fallbacks": row.fallbacks,
                    "viable": row.viable,
                    "detail": row.detail,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "kind": "mesh-readiness",
                "selection_only": true,
                "ready": rows.iter().all(|row| row["viable"] == true),
                "tiers": rows,
            })
        );
        return;
    }

    println!("⚒ mesh readiness — selection-only; no model requests\n");
    for row in rows {
        let mark = if row.viable { "✓" } else { "✗" };
        let fallback_label = match row.fallbacks {
            0 => "no fallback".to_string(),
            1 => "1 fallback".to_string(),
            n => format!("{n} fallbacks"),
        };
        println!(
            "  {mark} {:<8} {:<42} {fallback_label}",
            row.tier.as_str(),
            row.model
        );
        if !row.viable {
            println!("      → {}", row.detail);
        }
    }
    if rows.iter().all(|row| row.viable) {
        println!("\nMesh is ready for every task tier.");
    } else {
        println!(
            "\nMesh has no viable route for one or more tiers — run `forge doctor` for fixes."
        );
    }
}

fn mesh_budget_error_json(error: impl Display) -> String {
    serde_json::json!({
        "kind": "mesh-readiness",
        "ready": false,
        "error": {
            "type": "store",
            "message": format!("mesh budget unavailable: {error}"),
        },
    })
    .to_string()
}

fn load_mesh_budget(
    store: &Store,
    config: &forge_config::Config,
) -> Result<forge_mesh::BudgetState> {
    Ok(forge_mesh::BudgetState {
        spent_today_usd: store
            .spend_today_usd()
            .context("reading daily spend from the audit store")?,
        daily_cap_usd: config.mesh.daily_budget_usd,
        spent_week_usd: store
            .spend_this_week_usd()
            .context("reading weekly spend from the audit store")?,
        weekly_cap_usd: config.mesh.weekly_budget_usd,
        spent_month_usd: store
            .spend_this_month_usd()
            .context("reading monthly spend from the audit store")?,
        monthly_cap_usd: config.mesh.monthly_cap_usd,
        warn_fraction: config.mesh.warn_threshold,
        min_context_tokens: None,
    })
}

/// Name the secret store this process reads, on stderr so `--json` output stays parseable. A
/// `forge` bin that cargo built alongside the test suite carries the in-memory `test-secrets`
/// store and lists only keyless providers; without this line that looks exactly like every key
/// having vanished.
pub(crate) fn report_secret_backend() {
    let backend = forge_config::secret_store::backend();
    let prefix = if backend.is_blind() { "WARNING: " } else { "" };
    eprintln!("{prefix}reading keys from: {}", backend.describe());
}

/// The on-disk catalog when it is still fresh, otherwise a full discovery sweep. Read-only commands
/// that only explain the catalog (`forge mesh`, `forge benchmarks`) have no reason to re-ask ~35
/// providers on every invocation; `forge models` is the command that refreshes it.
async fn cached_or_discovered_catalog(config: &forge_config::Config) -> forge_mesh::ModelCatalog {
    match load_cached_catalog() {
        Some(cat) if !cat.is_empty() => cat,
        _ => discover_catalog(config).await,
    }
}

pub(crate) async fn mesh_explain(prompt: String, json: bool, smoke: bool) -> Result<()> {
    forge_config::inject_provider_keys();
    report_secret_backend();
    let config = super::load_config()?;
    let cat = cached_or_discovered_catalog(&config).await;
    if cat.is_empty() {
        println!(
            "no models discovered — set a provider key (`forge auth <provider>`) or run ollama"
        );
        return Ok(());
    }
    let store = open_store()?;
    // Codex prefers a fresh account-wide OAuth header reading; a fresh CLI rollout is the
    // no-cost fallback. Expired readings are never allowed to bias this route.
    refresh_codex_quota(&store).await;
    // OpenCode Go and Kimi Code publish their windows only through a poll, so `forge mesh`
    // refreshes them on the same cadence as Codex rather than showing an unobserved provider.
    refresh_polled_quotas(&store).await;
    // `/mesh` must score exactly like a real session: static benchmark data remains dominant,
    // while sufficiently broad local outcome evidence provides a small quality/latency tie-break.
    let cat = apply_outcome_calibration(cat, &store);
    refresh_claude_quota_if_stale(&store, 300).await;
    let readiness = forge_core::readiness::ProviderReadiness::snapshot(&config, &store);
    let quota = readiness.quota;
    let health = readiness.health;
    // A provider-wide exclusion silently removes every one of its aliases from the tables below;
    // without this the output looks like the mesh simply never liked that subscription.
    let excluded = store.current_excluded_providers().unwrap_or_default();

    if prompt.trim().is_empty() && !smoke {
        let windows = store.subscription_windows().unwrap_or_default();
        if json {
            println!(
                "{}",
                mesh_overview_json(&cat, &config, &quota, &excluded, &windows)
            );
        } else {
            mesh_overview(&cat, &config, &quota, &excluded, &windows);
        }
        return Ok(());
    }

    if smoke && !prompt.trim().is_empty() {
        anyhow::bail!("`forge mesh --smoke` does not take a prompt");
    }

    let budget = match load_mesh_budget(&store, &config) {
        Ok(budget) => budget,
        Err(error) => {
            let error = error.context("refusing to route without reliable spend data");
            if json {
                println!("{}", mesh_budget_error_json(&error));
                return Ok(());
            }
            return Err(error);
        }
    };
    let router = HeuristicRouter::new(config.clone())
        .with_pricing(pricing_with_fetched_rates(&config))
        .with_catalog(cat.clone());

    if smoke {
        let rows = mesh_smoke_rows(&router, budget, &health, &quota).await;
        print_mesh_smoke(&rows, json);
        if rows.iter().all(|row| row.viable) {
            return Ok(());
        }
        anyhow::bail!("mesh readiness check failed");
    }
    let project = std::env::current_dir()
        .map(|cwd| forge_core::project_context::compute(&cwd))
        .unwrap_or_default();
    let e = match config.mesh.classifier {
        ClassifierKind::Heuristic => {
            router.explain(&prompt, budget, &health, &quota, None, &project)
        }
        ClassifierKind::Llm | ClassifierKind::Hybrid => {
            // `forge mesh <prompt>` must describe the same LLM classification that a real turn
            // uses, rather than rendering a heuristic preview that can disagree with routing.
            let classifier: Arc<dyn Router> = Arc::new(LlmRouter::new(
                forge_core::zero_retention::guard(
                    Arc::new(
                        DispatchProvider::new(false)
                            .with_max_output_tokens(config.mesh.effective_max_output_tokens()),
                    ),
                    &config,
                ),
                classifier_candidates(&config, false),
                HeuristicRouter::new(config.clone())
                    .with_pricing(pricing_with_fetched_rates(&config))
                    .with_catalog(cat.clone()),
            ));
            let decision = classifier
                .route(&prompt, false, budget, &health, &quota, None, &project)
                .await;
            let fallback = decision.rationale.contains("llm classify unavailable");
            // `decide` appends the model-selection reason after an em dash. Keep only the
            // classifier portion here: `explain_classified` recomputes the same selection once,
            // avoiding duplicate “auto-selected …” text in the inspector.
            let classifier_reason = decision
                .rationale
                .split(" — ")
                .next()
                .unwrap_or(&decision.rationale)
                .to_string();
            let mut explained = router.explain_classified(
                &prompt,
                decision.tier,
                vec![classifier_reason],
                budget,
                &health,
                &quota,
                None,
            );
            explained.classifier_label = if fallback {
                "heuristic fallback (all LLM candidates unavailable)".to_string()
            } else {
                "llm".to_string()
            };
            explained
        }
    };
    if json {
        println!("{}", mesh_explanation_json(&e, &excluded));
    } else {
        print_mesh_explanation(&e, &excluded);
    }
    Ok(())
}

/// Record a subscription window fraction (0–100 pct) into the store, mapping it to a status. Used
/// to seed the mesh quota from the Claude/Codex rate-limit caches in the `forge mesh` CLI path.
///
/// `observed_at` is when the reading was actually OBSERVED (rollout line timestamp / file mtime)
/// — pass it for cache-derived readings so a re-seeded old observation can't mask a fresher one
/// (`Store::record_quota_at`'s stale guard). `None` means "observed now" (live probes).
///
/// `resets_at` is the window's reset instant when the source reports one (Claude's
/// `anthropic-ratelimit-unified-*-reset` headers). Without it the row can never be displayed or
/// paced against.
/// Probe Claude's subscription windows (5h, weekly, weekly Fable) when the stored reading is older
/// than `max_age` seconds. The probe is one tiny Haiku turn on the user's plan, so callers pick a
/// gate that matches how often they are asked. Skipped when the `claude` bridge is not routable.
pub(crate) async fn refresh_claude_quota_if_stale(store: &Store, max_age: i64) {
    if store
        .subscription_age_secs("claude-cli")
        .is_some_and(|age| age <= max_age)
        || !forge_provider::CliKind::ClaudeCode.routable()
    {
        return;
    }
    let limits = tokio::task::spawn_blocking(bridge_stats::probe_claude_limits)
        .await
        .unwrap_or_default();
    for (window, frac, resets_at) in limits {
        // Live probe — its observation time genuinely is now.
        seed_store_quota_with_reset(
            store,
            "claude-cli",
            &window,
            Some(frac * 100.0),
            None,
            resets_at,
        );
    }
}

pub(crate) fn seed_store_quota_with_reset(
    store: &Store,
    provider: &str,
    window: &str,
    pct: Option<f64>,
    observed_at: Option<i64>,
    resets_at: Option<i64>,
) {
    let Some(pct) = pct else { return };
    let frac = (pct / 100.0).clamp(0.0, 1.0);
    let status = forge_config::quota_status::status_from_fraction(frac);
    let hint = forge_types::QuotaHint {
        provider: provider.to_string(),
        window: window.to_string(),
        status,
        resets_at,
        fraction_used: Some(frac),
    };
    let _ = match observed_at {
        Some(ts) => store.record_quota_at(&hint, ts),
        None => store.record_quota(&hint),
    };
}

mod health;
pub(crate) use health::retire_verified_provider_exclusions;

mod presentation;
mod solve_cost_view;
pub(crate) use presentation::{
    mesh_explanation_json, mesh_overview, mesh_overview_json, print_mesh_explanation,
};

/// ones that rate-limit / fail auth / are down, so the mesh routes around them.
pub(crate) async fn probe_models(
    targets: &[String],
    config: &forge_config::Config,
    store: &Store,
) -> Result<()> {
    use std::time::Duration;
    let harness = config.mesh.bridge_mode == forge_config::BridgeMode::Harness;
    let provider = DispatchProvider::new(harness)
        .with_max_output_tokens(config.mesh.effective_max_output_tokens());
    let default_cooldown = Duration::from_secs(config.mesh.failover_cooldown_secs);
    let ping = [forge_types::Message::user("ping")];
    // Probe WITH a representative tool: the real agent loop always advertises tools, so a model
    // that can't do function calling (groq compound-mini, many OpenRouter models) must fail the
    // probe too — a no-tool ping would falsely pass it. This is what *confirms* a model (incl. any
    // marked "free") can actually serve a turn, not just answer a bare prompt.
    let probe_tool = [forge_provider::ToolSpec {
        name: "noop".to_string(),
        description: "A no-op used to verify the model accepts tool calls.".to_string(),
        schema: serde_json::json!({"type": "object", "properties": {}}),
    }];
    let mut sink = |_: forge_provider::StreamEvent| {};
    let mut auth_failed_providers = std::collections::HashSet::new();

    println!("probing {} model(s)…", targets.len());
    for m in targets {
        let provider_name = forge_config::provider_of(m);
        if auth_failed_providers.contains(provider_name) {
            println!("  ↷ {m} — provider auth already failed (skipped)");
            continue;
        }
        let res = tokio::time::timeout(
            Duration::from_secs(20),
            provider.complete(m, &ping, &probe_tool, &mut sink),
        )
        .await;
        match res {
            Ok(Ok(_)) => {
                store.clear_model_health(m).ok();
                store.clear_provider_health(provider_name).ok();
                println!("  ✓ {m}");
            }
            // A bad credential invalidates every alias for this provider. Persist a provider-wide
            // exclusion and stop probing its siblings; a later successful probe clears it.
            Ok(Err(e)) if e.is_auth() => {
                auth_failed_providers.insert(provider_name.to_string());
                if let Err(err) = store.exclude_provider(provider_name, e.reason()) {
                    eprintln!("  ⚠ {m}: provider exclusion not persisted: {err}");
                }
                println!(
                    "  ⊘ {provider_name} — {} (all aliases excluded)",
                    e.reason()
                );
            }
            // A PERMANENT incapability (no tool support / unaffordable) → exclude for a long window
            // so discovery stops resurrecting it every run.
            Ok(Err(e)) if e.is_permanent() => {
                if let Err(err) = store.exclude_model(m, e.reason()) {
                    eprintln!("  ⚠ {m}: exclusion not persisted: {err}");
                }
                println!("  ⊘ {m} — {} (excluded)", e.reason());
            }
            Ok(Err(e)) if e.is_retryable() => {
                let cooldown = e.cooldown(default_cooldown);
                if let Err(err) = store.bench_for(m, cooldown, e.reason()) {
                    eprintln!("  ⚠ {m}: benching not persisted: {err}");
                }
                println!("  ✗ {m} — {} (benched {}s)", e.reason(), cooldown.as_secs());
            }
            Ok(Err(e)) => {
                // Non-retryable (e.g. the ping payload upset the model) → don't bench it.
                println!("  ? {m} — {} (not benched)", e.reason());
            }
            Err(_) => {
                if let Err(err) = store.bench_for(m, default_cooldown, "probe timeout") {
                    eprintln!("  ⚠ {m}: benching not persisted: {err}");
                }
                println!(
                    "  ✗ {m} — timeout (benched {}s)",
                    default_cooldown.as_secs()
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod bridge_harness_tests {
    use super::*;

    #[test]
    fn classifier_uses_a_stable_fixed_order_independent_of_catalog_contents() {
        let expected = [
            "groq::openai/gpt-oss-20b",
            "groq::groq/compound-mini",
            "groq::openai/gpt-oss-120b",
            "cerebras::gpt-oss-120b",
        ];

        assert_eq!(
            classifier_candidates(&forge_config::Config::default(), true),
            expected
        );
        // `classifier_candidates` takes no catalog at all — that is precisely why the order is
        // catalog-independent, so this test pins the property by construction rather than by
        // comparing two catalogs it never passes in.
        assert_eq!(
            classifier_candidates(&forge_config::Config::default(), true),
            expected
        );
    }

    #[test]
    fn classifier_falls_back_after_a_dead_configured_model() {
        let mut config = forge_config::Config::default();
        config.mesh.classifier_model = Some("groq::permanently-dead".into());

        assert_eq!(
            classifier_candidates(&config, true),
            [
                "groq::permanently-dead",
                "groq::groq/compound-mini",
                "groq::openai/gpt-oss-120b",
                "cerebras::gpt-oss-120b",
            ]
        );
    }

    #[test]
    fn zero_retention_never_sends_the_prompt_to_a_retaining_classifier() {
        let mut config = forge_config::Config::default();
        config.privacy.zero_retention = true;
        assert!(classifier_candidates(&config, true).is_empty());
        config.mesh.classifier_model = Some("ollama::qwen3:4b".into());
        if std::env::var_os("OLLAMA_HOST").is_none() {
            assert_eq!(classifier_candidates(&config, true), ["ollama::qwen3:4b"]);
        }
    }

    #[test]
    fn mesh_budget_error_json_is_machine_readable_and_not_ready() {
        let value: serde_json::Value =
            serde_json::from_str(&mesh_budget_error_json("audit store is unavailable")).unwrap();
        assert_eq!(value["kind"], "mesh-readiness");
        assert_eq!(value["ready"], false);
        assert_eq!(value["error"]["type"], "store");
        assert_eq!(
            value["error"]["message"],
            "mesh budget unavailable: audit store is unavailable"
        );
    }

    #[test]
    fn serve_dispatch_provider_uses_configured_bridge_mode() {
        let mut config = forge_config::Config::default();
        config.mesh.bridge_mode = forge_config::BridgeMode::Harness;
        assert!(build_dispatch_provider(&config).harness_enabled());
        config.mesh.bridge_mode = forge_config::BridgeMode::Text;
        assert!(!build_dispatch_provider(&config).harness_enabled());
    }

    #[tokio::test]
    async fn mesh_smoke_has_a_viable_route_for_every_tier() {
        // A smoke run never calls a model. It exercises the actual selection seam, forcing each
        // task tier so an authenticated user can prove their current catalog is routeable before
        // they start a real task.
        let router = HeuristicRouter::new(forge_config::Config::default())
            .with_catalog(ModelCatalog::new(vec!["ollama::llama3.2".into()]));
        let rows = mesh_smoke_rows(
            &router,
            forge_mesh::BudgetState::default(),
            &forge_types::ModelHealth::default(),
            &forge_types::SubscriptionQuota::default(),
        )
        .await;

        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.viable), "rows: {rows:?}");
        assert_eq!(
            rows.iter().map(|row| row.tier).collect::<Vec<_>>(),
            vec![TaskTier::Trivial, TaskTier::Standard, TaskTier::Complex]
        );
    }
}

#[cfg(test)]
mod discovery_status_tests {
    use super::*;

    #[test]
    fn discovery_status_line_explains_failure_classes_and_fallbacks() {
        let failed = ProviderDiscoveryStatus {
            provider: "openai".into(),
            kind: DiscoveryStatusKind::Failed,
            models: 0,
            detail: Some("connection reset by peer".into()),
        };
        assert!(
            discovery_status_line(&failed).contains("discovery failed: connection reset by peer")
        );

        // A refused key is a verdict the user can act on, not a generic discovery failure.
        let refused = ProviderDiscoveryStatus {
            provider: "openai".into(),
            kind: DiscoveryStatusKind::Failed,
            models: 0,
            detail: Some("unauthorized".into()),
        };
        let line = discovery_status_line(&refused);
        assert!(!line.contains("discovery failed"), "{line}");
        assert!(line.contains("`forge auth openai` to replace"), "{line}");

        let timed_out = ProviderDiscoveryStatus {
            provider: "nim".into(),
            kind: DiscoveryStatusKind::TimedOut,
            models: 2,
            detail: Some("using configured seed models after 8s".into()),
        };
        let line = discovery_status_line(&timed_out);
        assert!(line.contains("timed out"));
        assert!(line.contains("using configured seed models"));
    }
}
