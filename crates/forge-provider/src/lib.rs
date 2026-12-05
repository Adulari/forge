//! The Forge `Provider` trait: a minimal, provider-neutral model interface that every
//! other crate depends on instead of any concrete SDK (ADR-0003). v0.1 ships one real
//! implementation (`GenAiProvider`, backed by the `genai` crate, covering Anthropic /
//! OpenAI / Ollama) plus a deterministic `MockProvider` for offline tests and the
//! walking skeleton.

use async_trait::async_trait;
use forge_types::{EffortLevel, Message, QuotaHint, ToolCall, Usage};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub mod agent_install;
mod bridge_answer;
mod cache_hints;
mod claude_bridge_auth;
mod claude_bridge_home;
pub use claude_bridge_auth::{
    bridge_auth_present, claude_bridge_env, BridgeAuth, BRIDGE_SETUP_HINT,
};
pub use claude_bridge_home::real_claude_config_dir;
mod chat_template_calls;
mod cli_provider;
mod codex_oauth;
mod codex_websocket;
mod custom_models;
mod dsml;
mod dsml_stream_guard;
mod embedder;
mod error;
mod genai_provider;
mod genai_tool_chunk_progress;
pub mod headroom;
mod key_failure;
mod mock;
mod mock_advisor;
mod mock_goal;
mod mock_long;
mod mock_soak;
mod mock_tools;
mod oauth_responses;
mod output_cap;
pub mod prompt_cache;
pub(crate) use prompt_cache::prompt_cache_key_unsupported;
mod refresh_lock;
mod system_placement;
pub use system_placement::last_image_turn;
mod tool_recovery;
pub mod wire_fingerprint;
pub mod wire_params;
mod xai_oauth;

pub use cli_provider::{
    codex_cli_detected_plan, codex_harness_preamble, codex_rollout_is_account_wide,
    BridgeModelSource, BridgeModels, ClaudeInitialization, ClaudeModelCapability, CliKind,
    CliProvider, BRIDGE_CLASSIFIER_MODEL_ENV, BRIDGE_PROVIDER_KEYS_ENV, SUBAGENT_SINK_ENV,
};

mod bridge_login;
pub use bridge_login::{
    any_bridge_logged_in, bridge_credentials, bridge_credentials_known_absent, CliCredentials,
};

pub use codex_oauth::{
    detected_plan as codex_oauth_detected_plan, exchange_code as exchange_codex_oauth_code,
    has_session as has_codex_oauth_session, is_pinned_codex_url,
    list_models as list_codex_oauth_models, probe_entitlement as probe_codex_entitlement,
    probe_quota as probe_codex_quota, CodexOauthProvider, CODEX_OAUTH_NAMESPACE,
};
pub use custom_models::CustomModel;
pub use embedder::{select_embedder, GenaiEmbedder};
pub use error::ProviderError;
pub use genai_provider::{
    bundled_http_client, conversation_id, falls_back_to_local_ollama, is_discoverable,
    list_custom_models, list_models, set_conversation_id, GenAiProvider,
};
pub use key_failure::{classify_key_failure, KeyFailure};
pub use mock::MockProvider;
pub use tool_recovery::{
    looks_like_unexecuted_tool_call, recover_text_tool_calls, repair_malformed_args,
    strip_tool_call_markup,
};
pub use xai_oauth::{
    has_session as has_xai_oauth_session, is_pinned_xai_url, list_models as list_xai_oauth_models,
    poll_for_tokens, probe_entitlement, start_device_login, EntitlementStatus, XaiOauthProvider,
    XAI_OAUTH_NAMESPACE,
};

/// Normalize legacy underscore-prefixed bridge/provider ids to the canonical hyphen form so
/// `codex_cli::gpt-5.6-luna` / `claude_cli::opus` / `xai_oauth::grok-4` work identically to their
/// hyphen forms.
pub fn normalize_model_id(model: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = model.strip_prefix("claude_cli::") {
        return std::borrow::Cow::Owned(format!("claude-cli::{rest}"));
    }
    if let Some(rest) = model.strip_prefix("codex_cli::") {
        return std::borrow::Cow::Owned(format!("codex-cli::{rest}"));
    }
    if let Some(rest) = model.strip_prefix("agy_cli::") {
        return std::borrow::Cow::Owned(format!("agy-cli::{rest}"));
    }
    if let Some(rest) = model.strip_prefix("xai_oauth::") {
        return std::borrow::Cow::Owned(format!("xai-oauth::{rest}"));
    }
    if let Some(rest) = model.strip_prefix("codex_oauth::") {
        return std::borrow::Cow::Owned(format!("codex-oauth::{rest}"));
    }
    std::borrow::Cow::Borrowed(model)
}

/// True when `model` routes to a subscription CLI bridge (`claude-cli::…` / `codex-cli::…` /
/// `agy-cli::…`). A bridge runs its OWN internal tool loop and returns the finished turn as a
/// single text response (no tool calls surface to the parent), so the parent must treat a bridge
/// response as terminal — it must NOT nudge it to "keep calling tools," which only re-runs the
/// whole bridge in confusion. `xai-oauth::…` is deliberately EXCLUDED: it's subscription-billed
/// like a bridge, but it's a normal single-turn API call whose tool calls DO surface to the
/// parent's own loop.
/// The one-time notice shown before a turn first runs on a CLI bridge. Exported so the session
/// can present it in Forge's own voice while the provider layer keeps a copy for the log.
pub const CLI_BRIDGE_NOTICE: &str = "CLI-bridge runs your locally-installed claude/codex; Forge \
     never sees your login. Using subscription CLIs from third-party tools may be restricted by \
     Anthropic/OpenAI terms — you run this at your own discretion. See \
     docs/features/provider-integrations.md.";

pub fn is_cli_bridge(model: &str) -> bool {
    let m = normalize_model_id(model);
    m.starts_with("claude-cli::") || m.starts_with("codex-cli::") || m.starts_with("agy-cli::")
}

/// TTL for [`detect_subscription_plans`]'s memoization. Short enough that a plan change (a fresh
/// `forge auth codex-oauth` login, a plan upgrade) is visible within a bounded window even if a
/// call site somehow misses [`invalidate_plan_cache`]; long enough to take the keyring/file-read
/// cost off the hot per-turn routing path. Named so it's greppable rather than a magic `60`.
/// Documented in docs/features/mesh-routing.md.
const PLAN_CACHE_TTL: Duration = Duration::from_secs(60);

/// A quota response is the backend's current account state, including a plan header. Keep that
/// observation only as long as the accompanying Codex quota is authoritative; an access-token
/// claim is merely a fallback when no fresh response has been seen.
const LIVE_CODEX_PLAN_TTL: Duration =
    Duration::from_secs(forge_types::CODEX_QUOTA_FRESHNESS_SECS as u64);

type PlanMap = std::collections::HashMap<String, String>;

/// Process-wide memoization for [`detect_subscription_plans`]. Deliberately NOT a process-lifetime
/// (`OnceLock`) cache: `forge mcp agent` / `forge mcp-serve` are long-lived daemons, so a
/// permanent cache would keep serving a stale plan forever after the user switches ChatGPT plans
/// or accounts. The `Instant` timestamp makes it self-healing on a short TTL instead.
static PLAN_CACHE: Mutex<Option<(Instant, PlanMap)>> = Mutex::new(None);

/// Fresh `x-codex-plan-type` observed from the account-wide Responses headers. Unlike the JWT
/// claim this reflects a just-accepted request, which is why it wins after an account upgrades.
static LIVE_CODEX_PLAN: Mutex<Option<(Instant, String)>> = Mutex::new(None);

/// Per-account ChatGPT plan, detected live from OAuth state and memoized for [`PLAN_CACHE_TTL`].
/// The uncached lookup (see [`detect_subscription_plans_uncached`]) does an OS keyring read (a
/// D-Bus roundtrip on Linux) plus an `auth.json` file read; `Session::live_quota` calls this from
/// 7 sites in forge-core, several per turn, on the hot routing path, so doing both on every call
/// is wasteful. A plain process-lifetime cache would be wrong here (see [`PLAN_CACHE`]'s doc) — a
/// 60s TTL self-heals without a restart, and [`invalidate_plan_cache`] forces an immediate refresh
/// right after a fresh OAuth login. The empty map (no codex session at all — the common case for
/// users who never used codex) is cached exactly like a non-empty result: it is a legitimate
/// answer, not "no cache yet".
/// Documented in docs/features/mesh-routing.md.
pub fn detect_subscription_plans() -> std::collections::HashMap<String, String> {
    cached_or_fetch(
        &PLAN_CACHE,
        PLAN_CACHE_TTL,
        detect_subscription_plans_uncached,
    )
}

/// Clear the memoized plan cache so the next [`detect_subscription_plans`] call re-fetches
/// immediately instead of waiting up to [`PLAN_CACHE_TTL`]. Call this right after a successful
/// subscription OAuth login — see `forge-cli`'s `invalidate_catalog_cache`, called from the same
/// `forge auth codex-oauth` / `forge auth xai-oauth` sites in `commands/local.rs`.
/// Documented in docs/features/mesh-routing.md.
pub fn invalidate_plan_cache() {
    clear_cache(&PLAN_CACHE);
    if let Ok(mut plan) = LIVE_CODEX_PLAN.lock() {
        *plan = None;
    }
}

/// Record a current plan returned by the authoritative Codex backend. Called only after a
/// successful OAuth response, and deliberately never persisted: it expires with the quota
/// observation and a future account switch cannot inherit it.
pub(crate) fn record_live_codex_plan(plan: &str) {
    let plan = plan.trim().to_string();
    if plan.is_empty() {
        return;
    }
    if let Ok(mut latest) = LIVE_CODEX_PLAN.lock() {
        *latest = Some((Instant::now(), plan));
    }
    // A route may ask for plans within the normal 60s JWT-cache TTL immediately after this
    // response; make the freshly observed header visible without waiting for that TTL.
    clear_cache(&PLAN_CACHE);
}

/// The fresh backend plan observed in this process, if any. Consumers persist it alongside the
/// quota snapshot when a completed OAuth turn crosses a process boundary.
pub fn fresh_live_codex_plan() -> Option<String> {
    let guard = LIVE_CODEX_PLAN.lock().ok()?;
    let (observed, plan) = guard.as_ref()?;
    (observed.elapsed() <= LIVE_CODEX_PLAN_TTL).then(|| plan.clone())
}

fn clear_cache(cache: &Mutex<Option<(Instant, PlanMap)>>) {
    // A poisoned lock means some earlier fetch panicked mid-update; either way an absent cache
    // is safe (the next call just re-fetches), so there's nothing to propagate here.
    if let Ok(mut guard) = cache.lock() {
        *guard = None;
    }
}

/// Generic TTL-cache-or-fetch over a `Mutex<Option<(Instant, PlanMap)>>`. The lock is held across
/// the `fetch()` call itself (not just the read/write of the cached value): a cold or
/// just-expired cache under concurrent callers must serialize onto a SINGLE fetch rather than each
/// caller independently hitting the keyring/disk. That's a deliberate trade of a slightly longer
/// lock hold (one keyring/file read, on a call gated by a 60s cooldown) for "never double-fetch".
fn cached_or_fetch(
    cache: &Mutex<Option<(Instant, PlanMap)>>,
    ttl: Duration,
    fetch: impl FnOnce() -> PlanMap,
) -> PlanMap {
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((fetched_at, plans)) = guard.as_ref() {
        if fetched_at.elapsed() < ttl {
            return plans.clone();
        }
    }
    let plans = fetch();
    *guard = Some((Instant::now(), plans.clone()));
    plans
}

/// Uncached body of [`detect_subscription_plans`] (Fix 4, docs/design/subscription-efficiency-routing.md):
/// `codex-oauth` from the active provider-oauth account's access-token JWT, `codex-cli` from the
/// official CLI's own `~/.codex/auth.json`. Both surfaces bill the SAME ChatGPT account, so a
/// detected plan cannot disagree between them by construction. No entry for `claude-cli` /
/// `agy-cli` / `xai-oauth`: none of their tokens carry a plan claim, so they keep whatever
/// `[mesh.subscriptions]` says — never fabricated. Each half degrades independently to no entry
/// (missing session / missing file / no claim), never a panic or an error.
fn detect_subscription_plans_uncached() -> std::collections::HashMap<String, String> {
    merge_detected_codex_plans(
        fresh_live_codex_plan(),
        codex_oauth::detected_plan(),
        cli_provider::codex_cli_detected_plan(),
    )
}

/// Fold the three evidence tiers into the plan map without I/O, keeping the precedence testable.
/// A fresh header is one account-wide observation, so it deliberately synchronizes both Codex
/// surfaces rather than letting an older CLI JWT show a contradictory plan.
fn merge_detected_codex_plans(
    fresh_header: Option<String>,
    oauth_jwt: Option<String>,
    cli_jwt: Option<String>,
) -> PlanMap {
    let mut plans = PlanMap::new();
    if let Some(plan) = fresh_header {
        plans.insert("codex-oauth".to_string(), plan.clone());
        plans.insert("codex-cli".to_string(), plan);
        return plans;
    }
    if let Some(plan) = oauth_jwt {
        plans.insert("codex-oauth".to_string(), plan);
    }
    if let Some(plan) = cli_jwt {
        plans.insert("codex-cli".to_string(), plan);
    }
    plans
}

#[cfg(test)]
mod plan_cache_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn second_call_within_ttl_does_not_refetch() {
        let cache: Mutex<Option<(Instant, PlanMap)>> = Mutex::new(None);
        let calls = AtomicUsize::new(0);
        let fetch = || {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut m = HashMap::new();
            m.insert("codex-cli".to_string(), "plus".to_string());
            m
        };

        let first = cached_or_fetch(&cache, Duration::from_secs(60), fetch);
        let second = cached_or_fetch(&cache, Duration::from_secs(60), fetch);

        assert_eq!(first, second);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "second call must hit the cache"
        );
    }

    #[test]
    fn call_after_ttl_elapsed_refetches() {
        let mut stale = HashMap::new();
        stale.insert("codex-oauth".to_string(), "stale-plan".to_string());
        // Seed with a timestamp already past the TTL instead of sleeping 60s in a test.
        let expired_at = Instant::now() - Duration::from_secs(61);
        let cache: Mutex<Option<(Instant, PlanMap)>> = Mutex::new(Some((expired_at, stale)));
        let calls = AtomicUsize::new(0);
        let fetch = || {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut m = HashMap::new();
            m.insert("codex-oauth".to_string(), "fresh-plan".to_string());
            m
        };

        let plans = cached_or_fetch(&cache, Duration::from_secs(60), fetch);

        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "expired entry must be re-fetched"
        );
        assert_eq!(
            plans.get("codex-oauth").map(String::as_str),
            Some("fresh-plan"),
            "must return the fresh fetch, not the stale seeded value"
        );
    }

    #[test]
    fn empty_map_result_is_cached() {
        let cache: Mutex<Option<(Instant, PlanMap)>> = Mutex::new(None);
        let calls = AtomicUsize::new(0);
        let fetch = || {
            calls.fetch_add(1, Ordering::SeqCst);
            HashMap::new()
        };

        let first = cached_or_fetch(&cache, Duration::from_secs(60), fetch);
        let second = cached_or_fetch(&cache, Duration::from_secs(60), fetch);

        assert!(first.is_empty());
        assert!(second.is_empty());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "an empty result is still a cache hit on the second call"
        );
    }

    #[test]
    fn invalidate_forces_refetch() {
        // Exercises the same `clear_cache` helper `invalidate_plan_cache()` calls on the real
        // static, but on a local cache so this test never touches the real keyring/auth.json.
        let cache: Mutex<Option<(Instant, PlanMap)>> = Mutex::new(None);
        let calls = AtomicUsize::new(0);
        let fetch = || {
            calls.fetch_add(1, Ordering::SeqCst);
            HashMap::new()
        };

        let _ = cached_or_fetch(&cache, Duration::from_secs(60), fetch);
        let _ = cached_or_fetch(&cache, Duration::from_secs(60), fetch);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        clear_cache(&cache);

        let _ = cached_or_fetch(&cache, Duration::from_secs(60), fetch);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "invalidation must force the next call to re-fetch"
        );
    }

    #[test]
    fn concurrent_calls_do_not_deadlock_or_double_fetch() {
        let cache = Arc::new(Mutex::<Option<(Instant, PlanMap)>>::new(None));
        let calls = Arc::new(AtomicUsize::new(0));

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let calls = Arc::clone(&calls);
                std::thread::spawn(move || {
                    let plans = cached_or_fetch(&cache, Duration::from_secs(60), || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(20));
                        let mut m = HashMap::new();
                        m.insert("codex-oauth".to_string(), "pro".to_string());
                        m
                    });
                    assert_eq!(plans.get("codex-oauth").map(String::as_str), Some("pro"));
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("worker thread must not panic");
        }

        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "concurrent cold-cache callers must serialize onto a single fetch"
        );
    }

    #[test]
    fn fresh_backend_plan_overrides_stale_jwts_for_both_codex_surfaces() {
        let plans = merge_detected_codex_plans(
            Some("pro".to_string()),
            Some("prolite".to_string()),
            Some("prolite".to_string()),
        );
        assert_eq!(plans.get("codex-oauth").map(String::as_str), Some("pro"));
        assert_eq!(plans.get("codex-cli").map(String::as_str), Some("pro"));
    }
}

/// True only for request validation failures that explicitly identify a message/cache-point hint.
pub(crate) fn cache_control_unsupported(error: &ProviderError) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    (text.contains("cache_control") || text.contains("cachepoint") || text.contains("cache point"))
        && [
            "unsupported",
            "not supported",
            "doesn't support",
            "does not support",
            "unknown",
            "unrecognized",
            "not permitted",
            "not allowed",
            "extra inputs",
            "extra_forbidden",
            "invalid",
            "unexpected",
        ]
        .iter()
        .any(|marker| text.contains(marker))
}

/// Whether Gemini rejected an explicit `cachedContent` resource reference. The caller can safely
/// retry with the original full prompt because this is detected before any successful stream data.
pub(crate) fn gemini_cached_content_rejected(error: &ProviderError) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    (text.contains("cachedcontent") || text.contains("cached content"))
        && [
            "invalid",
            "not found",
            "expired",
            "unsupported",
            "not supported",
            "cannot",
            "can not",
            "not permitted",
            "permission",
            "mismatch",
        ]
        .iter()
        .any(|marker| text.contains(marker))
}

#[cfg(test)]
mod prompt_cache_compat_tests {
    use super::*;

    #[test]
    fn recognizes_only_cache_key_validation_failures() {
        assert!(prompt_cache_key_unsupported(&ProviderError::Request(
            "Unsupported parameter: prompt_cache_key".into()
        )));
        assert!(prompt_cache_key_unsupported(&ProviderError::Capability(
            "extra_forbidden at body.prompt_cache_key".into()
        )));
        assert!(!prompt_cache_key_unsupported(&ProviderError::Request(
            "Unsupported parameter: temperature".into()
        )));
        assert!(!prompt_cache_key_unsupported(&ProviderError::Unavailable(
            "prompt_cache_key request timed out".into()
        )));

        assert!(cache_control_unsupported(&ProviderError::Request(
            "cachePoint is not supported by this model".into()
        )));
        assert!(cache_control_unsupported(&ProviderError::Capability(
            "extra_forbidden: messages.0.content.1.cache_control".into()
        )));
        // Bedrock's own wording for a model outside its prompt-caching list (Kimi K3).
        assert!(cache_control_unsupported(&ProviderError::Request(
            "This model doesn't support the cachePoint field. Remove cachePoint and try again."
                .into()
        )));
        assert!(!cache_control_unsupported(&ProviderError::Request(
            "cache lookup temporarily unavailable".into()
        )));
        assert!(gemini_cached_content_rejected(&ProviderError::Request(
            "CachedContent cachedContents/123 not found".into()
        )));
        assert!(!gemini_cached_content_rejected(
            &ProviderError::Unavailable("cached content backend temporarily unavailable".into())
        ));
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn is_cli_bridge_detects_both_forms() {
        assert!(is_cli_bridge("claude-cli::opus"));
        assert!(is_cli_bridge("codex-cli::gpt-5.5"));
        assert!(is_cli_bridge("claude_cli::opus"), "legacy underscore form");
        assert!(
            is_cli_bridge("codex_cli::gpt-5.5"),
            "legacy underscore form"
        );
        assert!(is_cli_bridge("agy-cli::gemini-3.5-flash"), "antigravity");
        assert!(
            is_cli_bridge("agy_cli::gemini-3.1-pro"),
            "antigravity legacy underscore form"
        );
        assert!(!is_cli_bridge("openrouter::google/gemini-3.5-flash"));
        assert!(!is_cli_bridge("gemini::gemini-3.5-flash"));
        assert!(!is_cli_bridge("ollama::llama3.2"));
        assert!(
            !is_cli_bridge("xai-oauth::grok-4"),
            "subscription-billed but not a bridge loop"
        );
    }

    #[test]
    fn normalize_model_id_handles_xai_oauth_legacy_underscore() {
        assert_eq!(normalize_model_id("xai_oauth::grok-4"), "xai-oauth::grok-4");
        assert_eq!(normalize_model_id("xai-oauth::grok-4"), "xai-oauth::grok-4");
        assert_eq!(
            normalize_model_id("codex_oauth::gpt-5.5"),
            "codex-oauth::gpt-5.5"
        );
    }

    #[test]
    fn is_context_overflow_sniffs_the_message_but_not_plain_outages() {
        // Providers surface overflow as Unavailable/Request/RateLimited with a telltale message.
        assert!(ProviderError::Unavailable(
            "This model's maximum context length is 128000 tokens".into()
        )
        .is_context_overflow());
        assert!(
            ProviderError::Request("input is too large for the context window".into())
                .is_context_overflow()
        );
        // A genuine outage / rate-limit is NOT an overflow — it must fail over, not compact.
        assert!(!ProviderError::Unavailable("502 bad gateway".into()).is_context_overflow());
        assert!(!ProviderError::RateLimited {
            message: "429 slow down".into(),
            retry_after: None
        }
        .is_context_overflow());
        assert!(!ProviderError::Auth("401".into()).is_context_overflow());
    }

    #[test]
    fn auth_and_capability_are_permanent_transient_outages_are_not() {
        // Permanent → excluded (long window + re-probe), never re-tried at the top of every turn.
        // A bad/missing credential and a tool-incapable model both recur identically every call.
        assert!(ProviderError::Auth("401 unauthorized".into()).is_permanent());
        assert!(ProviderError::Capability("no tool calling".into()).is_permanent());
        // Transient → short bench + fail over (the provider may recover on its own).
        assert!(!ProviderError::Unavailable("502".into()).is_permanent());
        assert!(!ProviderError::RateLimited {
            message: "429".into(),
            retry_after: None
        }
        .is_permanent());
        // All four still fail over to another model; only Request("…") is non-retryable.
        assert!(ProviderError::Auth("403".into()).is_retryable());
        assert!(!ProviderError::Request("malformed".into()).is_retryable());
    }
}

/// A tool advertised to the model so it can choose to call it.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments object.
    pub schema: serde_json::Value,
}

/// Internal argument marker used when a provider reports that its native output limit cut a
/// structured tool call off mid-JSON. Core turns this into an actionable tool result so the model
/// can retry in smaller chunks; it must never execute the salvaged prefix as a real file write.
pub const TRUNCATED_TOOL_ARGS_KEY: &str = "__forge_truncated_tool_arguments";

/// The result of a single model completion: text, any requested tool calls, and usage.
#[derive(Debug, Clone, Default)]
pub struct ModelResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    /// The model's private thinking for THIS reply, when the provider returned it separately from
    /// the answer. Kept because some thinking-mode APIs require it back verbatim on the next
    /// request: DeepSeek answers `The reasoning_content in the thinking mode must be passed back
    /// to the API` and rejects the turn, which made every tool-using turn die right after the
    /// first tool result. Never shown as the answer and never part of `content`.
    pub reasoning: String,
    /// Provider-native output items (Responses API encrypted `reasoning` items) the next request
    /// must replay ahead of this reply's own items. Empty for providers that return none.
    pub reasoning_items: Vec<serde_json::Value>,
    /// Subscription quota observations surfaced by a CLI bridge this turn (Claude's
    /// `rate_limit_event` / Codex rollout). Empty for API providers / when the bridge
    /// reported nothing. Multiple entries when both the 5h and weekly windows were observed.
    pub quotas: Vec<QuotaHint>,
}

impl ModelResponse {
    pub fn wants_tools(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}

/// A streamed event produced by a provider during a completion. Lets the UI animate not just
/// the answer but the model's *reasoning* and (for the agentic CLI bridge) its tool activity.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// A provider-native stream event arrived but does not yet form user-visible text, reasoning,
    /// or a complete tool call. OpenAI-compatible adapters can stream a large function argument
    /// through many such deltas while buffering it for safe end-of-stream JSON decoding. Keeping
    /// this private heartbeat separate prevents the core idle watchdog from aborting healthy
    /// large tool calls without ever exposing or executing partial arguments.
    ProviderActivity,
    /// A tool call's arguments are being streamed (content-free): tool name and cumulative
    /// argument chars. Counts as provider liveness exactly like `ProviderActivity`.
    ProviderToolInput { name: String, chars: usize },
    /// Hidden model thinking is in progress: cumulative estimated tokens. Liveness like
    /// `ProviderActivity`.
    ProviderThinking { tokens: u64 },
    /// A delta of the assistant's answer text (accumulates into [`ModelResponse::content`]).
    Text(String),
    /// A delta of the model's reasoning/thinking — shown live but NOT part of the final answer.
    Reasoning(String),
    /// The agent started a tool call. Emitted by the CLI bridge, whose agent loop runs tools
    /// itself; genai providers leave tool execution to forge-core and don't emit this.
    ToolStarted { name: String, args: String },
    /// A tool call finished (CLI bridge only).
    ToolFinished {
        name: String,
        ok: bool,
        summary: String,
    },
    /// How many model calls the bridged CLI's own agent loop made inside the turn that just
    /// finished (Claude Code; the whole loop is one `complete()` here, so one response and one
    /// usage row would otherwise be all a session could ever count).
    ModelCalls(u64),
    /// A subagent was spawned. Emitted by the CLI bridge by tailing the out-of-band event sink
    /// that `forge mcp-serve` writes (so bridge-spawned subagents are visible in the TUI just
    /// like native ones — RFC subagent-orchestration Phase 3c).
    SubagentStarted {
        id: String,
        agent: String,
        task: String,
    },
    /// A live activity snippet from a still-running subagent (CLI bridge only).
    SubagentProgress { id: String, snippet: String },
    /// A subagent finished (CLI bridge only).
    SubagentFinished {
        id: String,
        agent: String,
        ok: bool,
        summary: String,
        cost_usd: f64,
    },
    /// The task list changed inside a bridged turn (the bridge model called `update_tasks` in the
    /// `mcp-serve` process). Tailed from the out-of-band sink so the TUI's sticky task panel
    /// updates LIVE during the turn, not only on completion (CLI bridge only).
    Tasks(Vec<forge_types::TodoItem>),
    /// The bridge model proposed a plan (`present_plan` in the `mcp-serve` process). Tailed from
    /// the out-of-band sink so the parent renders the plan card and runs the approval flow at turn
    /// end, exactly like the in-process path (CLI bridge only).
    Plan(forge_types::PlanProposal),
    /// Forge's own MCP tool server (`forge mcp-serve`, spawned by the bridged CLI to expose
    /// `mcp__forge__*` write tools) FAILED TO START this turn — the child logged an MCP-startup /
    /// `resources/list` failure, so the model ran with the filesystem effectively read-only and
    /// could not edit anything. Distinct from "the model chose not to edit": the tools were not
    /// available at all. The harness uses it to classify + retry a toolless bridge turn instead of
    /// scoring a silent empty completion as a clean run. `reason` carries the child's stderr signature
    /// (CLI bridge only). Evidence: a codex-cli::gpt-5.5 SWE-bench sweep hit this on ~7/15 instances,
    /// each of which then submitted an empty patch. Root cause of the ENOENT (sandbox vs load) is
    /// intermittent and unconfirmed; the respawn on retry usually clears it.
    ToolsUnavailable { reason: String },
    /// A bridged tool call needs the user's confirmation: `forge mcp-serve` reached an `Ask`
    /// permission decision. The parent asks through its own presenter — the same prompt a native
    /// tool raises, in the TUI or on a phone — and writes the answer (`allow`, `always`, `deny`)
    /// to `answer_path`, which the waiting `mcp-serve` polls (CLI bridge only).
    PermissionRequest {
        tool: String,
        side_effect: forge_types::SideEffect,
        answer_path: std::path::PathBuf,
        /// The call's arguments, so the prompt names what it acts on (the file, the command).
        args: Option<serde_json::Value>,
        /// The change a write would make, so the prompt shows the same diff a native write does.
        diff: Option<Box<forge_types::FileDiff>>,
    },
    /// `forge mcp-serve`'s progress ledger stopped this bridged turn: the model's calls were going
    /// nowhere, and every call since is refused with an instruction to answer. `headline` is what
    /// the person is told. The parent ends the turn as stalled instead of re-driving a plan that
    /// is not moving (CLI bridge only).
    Stall { headline: String },
}

/// A sink for [`StreamEvent`]s as they arrive (text, reasoning, tool activity).
pub type EventSink<'a> = dyn FnMut(StreamEvent) + Send + 'a;

mod options;
pub use options::{CheckpointContext, CompletionOptions, ResponseFormat, BRIDGE_WORKSPACE_ENV};

/// Models that serve multi-million-token prompts and may send nothing at all while they prefill.
fn is_long_prefill_model(model: &str) -> bool {
    model.starts_with("subq::")
}

/// The most silence a COLD prompt of `prompt_tokens` can legitimately cost before the first
/// response byte, for a model that prefills multi-million-token prompts without keepalives.
///
/// SubQ documents keepalive comments only for its Responses API; on chat completions a 4M-token
/// prefill may send nothing for a long time, so the generic 120 s first-event deadline would kill a
/// healthy request. A fixed 120 s floor plus a quarter of a millisecond per prompt token (about
/// 370 s at 1M tokens, 1,120 s at 4M) is generous against the provider's published 5M-tokens/min
/// ingest rate. `None` for every other model: their own deadlines stand.
pub fn prefill_allowance(model: &str, prompt_tokens: u64) -> Option<std::time::Duration> {
    is_long_prefill_model(model)
        .then(|| std::time::Duration::from_secs(120 + prompt_tokens / 4_000))
}

/// A cheap upper-ish estimate of a prompt's size for deadline sizing (4 bytes ~ 1 token, rounded
/// toward more tokens). Not for billing or context accounting.
pub(crate) fn rough_prompt_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|m| {
            let calls: usize = m.tool_calls.iter().map(|c| c.args.to_string().len()).sum();
            let reasoning = m.reasoning.as_ref().map_or(0, String::len);
            (m.content.len() + calls + reasoning) as u64 / 3
        })
        .sum()
}

pub(crate) fn effective_output_token_cap(
    provider_cap: Option<u32>,
    per_call_cap: Option<u32>,
) -> Option<u32> {
    match (
        provider_cap.filter(|cap| *cap > 0),
        per_call_cap.filter(|cap| *cap > 0),
    ) {
        (Some(global), Some(per_call)) => Some(global.min(per_call)),
        (Some(global), None) => Some(global),
        (None, per_call) => per_call,
    }
}

/// A model backend. Implement this trait (and nothing in the core) to add a provider.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Run one completion against `model` given the transcript and the available tools.
    /// Streamed events (text, reasoning, tool activity) are delivered to `on_event` as they
    /// arrive; the full answer text is also returned in [`ModelResponse::content`].
    async fn complete(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_event: &mut EventSink<'_>,
    ) -> Result<ModelResponse, ProviderError>;

    /// Like [`complete`] but accepts extra per-call options (e.g. effort / thinking intensity).
    /// The default implementation ignores `opts` and delegates to [`complete`], so existing
    /// backends need not change. Override in providers that support the options.
    async fn complete_with(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        opts: &CompletionOptions,
        on_event: &mut EventSink<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let _ = opts;
        self.complete(model, messages, tools, on_event).await
    }

    /// Minimum silence budget the caller's OUTER stream watchdog should allow for `model`. A CLI
    /// bridge owns its own (larger) inner idle window and classifies stalls itself; an outer
    /// watchdog tighter than that kills a legitimately quiet turn (long thinking, auto-compaction)
    /// and, via the bridge's process-group guard, any tool running under it. `None` = no opinion.
    fn stream_idle_hint(&self, model: &str) -> Option<std::time::Duration> {
        let _ = model;
        None
    }

    /// The size, in tokens, of the context a CLI bridge's own process held at its last request for
    /// conversation `owner`. A bridge runs the tool loop itself, so its history (every file read,
    /// every build log) is invisible to Forge's transcript; this is the only honest measure of how
    /// full that context is. `None` for providers that don't track it.
    fn context_fill(&self, model: &str, owner: &str) -> Option<u64> {
        let _ = (model, owner);
        None
    }

    /// Start, in the background of the caller, whatever a first turn on `model` would otherwise
    /// pay for before its prompt can be sent: a CLI bridge's process start and tool-server
    /// handshake. A hint. A provider with nothing to warm does nothing, and a turn that arrives
    /// first pays the cost as it always did. `checkpoint` and `effort` must be what that turn will
    /// pass, or the warmed process cannot serve it.
    async fn prewarm(
        &self,
        model: &str,
        checkpoint: &CheckpointContext,
        effort: Option<EffortLevel>,
    ) {
        let _ = (model, checkpoint, effort);
    }
}

/// Routes each turn to a backend by the model id's `provider::` prefix: `claude-cli::…` /
/// `codex-cli::…` go to the subscription CLI bridge; everything else goes to the genai-backed
/// API providers. This is the single `Provider` the CLI installs for a real session.
pub struct DispatchProvider {
    genai: GenAiProvider,
    claude_cli: CliProvider,
    codex_cli: CliProvider,
    /// Google Antigravity (`agy`) — text-mode only (no MCP), so always built `with_harness(false)`.
    agy_cli: CliProvider,
    xai_oauth: XaiOauthProvider,
    codex_oauth: CodexOauthProvider,
    /// One-time CLI-bridge ToS/discretion notice (FR-Part-B AC-B8).
    notice: std::sync::Once,
}

impl DispatchProvider {
    /// `harness` = run CLI-bridge turns through Forge's MCP tool server + permission gate
    /// (RFC Phase 2); `false` runs the CLI as its own agent (Phase 1).
    pub fn new(harness: bool) -> Self {
        Self {
            genai: GenAiProvider::new(),
            claude_cli: CliProvider::claude_code().with_harness(harness),
            codex_cli: CliProvider::codex().with_harness(harness),
            // agy has no MCP/`--tools` wiring → always text mode, never the Forge-MCP harness.
            agy_cli: CliProvider::antigravity().with_harness(false),
            xai_oauth: XaiOauthProvider::new(),
            codex_oauth: CodexOauthProvider::new(),
            notice: std::sync::Once::new(),
        }
    }

    /// Whether both supported MCP CLI bridges are using Forge's harness mode.
    pub fn harness_enabled(&self) -> bool {
        self.claude_cli.harness_enabled() && self.codex_cli.harness_enabled()
    }

    /// Cap output tokens on the genai (API-provider) and xAI-OAuth paths. `0` disables the cap.
    /// The CLI bridges manage their own output, so this doesn't affect them.
    pub fn with_max_output_tokens(mut self, cap: u32) -> Self {
        self.genai = self.genai.with_max_output_tokens(cap);
        self.xai_oauth = self.xai_oauth.with_max_output_tokens(cap);
        self.codex_oauth = self.codex_oauth.with_max_output_tokens(cap);
        self
    }

    /// The CLI-bridge terms notice. It goes to the LOG, not the user's turn output: a
    /// `tracing::warn!` in the middle of a run renders with a timestamp and module path, unlike
    /// every other user-facing line, and it lands mid-stream between the routing line and the
    /// model's first token. The session emits the same text once through the presenter instead,
    /// so it reads like the rest of Forge and appears before the turn starts.
    fn cli_notice(&self) {
        self.notice.call_once(|| {
            tracing::debug!(
                "CLI-bridge runs your locally-installed claude/codex; Forge never sees your \
                 login. Using subscription CLIs from third-party tools may be restricted by \
                 Anthropic/OpenAI terms — you run this at your own discretion. See \
                 docs/features/provider-integrations.md."
            );
        });
    }
}

impl DispatchProvider {
    fn cli_for(&self, model: &str) -> Option<&CliProvider> {
        let model = normalize_model_id(model);
        let model = model.as_ref();
        if model.starts_with("claude-cli::") {
            Some(&self.claude_cli)
        } else if model.starts_with("codex-cli::") {
            Some(&self.codex_cli)
        } else if model.starts_with("agy-cli::") {
            Some(&self.agy_cli)
        } else {
            None
        }
    }
}

impl Default for DispatchProvider {
    fn default() -> Self {
        Self::new(true)
    }
}

#[async_trait]
impl Provider for DispatchProvider {
    fn stream_idle_hint(&self, model: &str) -> Option<std::time::Duration> {
        self.cli_for(model)?.stream_idle_hint(model)
    }

    fn context_fill(&self, model: &str, owner: &str) -> Option<u64> {
        self.cli_for(model)?.context_fill(model, owner)
    }

    async fn prewarm(
        &self,
        model: &str,
        checkpoint: &CheckpointContext,
        effort: Option<EffortLevel>,
    ) {
        let model = normalize_model_id(model);
        if model.starts_with("claude-cli::") {
            self.claude_cli.prewarm(&model, checkpoint, effort).await;
        }
    }

    async fn complete(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_event: &mut EventSink<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let model = normalize_model_id(model);
        let model = model.as_ref();
        if model.starts_with("claude-cli::") {
            self.cli_notice();
            self.claude_cli
                .complete(model, messages, tools, on_event)
                .await
        } else if model.starts_with("codex-cli::") {
            self.cli_notice();
            self.codex_cli
                .complete(model, messages, tools, on_event)
                .await
        } else if model.starts_with("agy-cli::") {
            self.cli_notice();
            self.agy_cli
                .complete(model, messages, tools, on_event)
                .await
        } else if model.starts_with("xai-oauth::") {
            self.xai_oauth
                .complete(model, messages, tools, on_event)
                .await
        } else if model.starts_with("codex-oauth::") {
            self.codex_oauth
                .complete(model, messages, tools, on_event)
                .await
        } else {
            self.genai.complete(model, messages, tools, on_event).await
        }
    }

    async fn complete_with(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        opts: &CompletionOptions,
        on_event: &mut EventSink<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let model = normalize_model_id(model);
        let model = model.as_ref();
        if model.starts_with("claude-cli::") {
            self.cli_notice();
            self.claude_cli
                .complete_with(model, messages, tools, opts, on_event)
                .await
        } else if model.starts_with("codex-cli::") {
            self.cli_notice();
            self.codex_cli
                .complete_with(model, messages, tools, opts, on_event)
                .await
        } else if model.starts_with("agy-cli::") {
            self.cli_notice();
            self.agy_cli
                .complete_with(model, messages, tools, opts, on_event)
                .await
        } else if model.starts_with("xai-oauth::") {
            self.xai_oauth
                .complete_with(model, messages, tools, opts, on_event)
                .await
        } else if model.starts_with("codex-oauth::") {
            self.codex_oauth
                .complete_with(model, messages, tools, opts, on_event)
                .await
        } else {
            self.genai
                .complete_with(model, messages, tools, opts, on_event)
                .await
        }
    }
}
