//! `genai`-backed implementation of [`Provider`] (ADR-0003). genai 0.6 resolves an adapter
//! per `namespace::model` id, so this one backend covers Anthropic, OpenAI, Gemini, xAI,
//! DeepSeek, OpenRouter, Groq, OpenCode Zen (`opencode_go`), GitHub Models, MiMo, MiniMax,
//! Ollama, … plus Cerebras via a custom-endpoint resolver ([`build_client`]). Tool calling is
//! normalized: tools are advertised, the model's calls map back to Forge [`ToolCall`]s, and
//! prior tool results are replayed as genai tool responses so multi-step loops round-trip.

use crate::custom_models::CustomModel;
use async_trait::async_trait;
use forge_config::AzureProvider;
use forge_types::{EffortLevel, Message, Role, ToolCall, Usage};
use futures::StreamExt;
use genai::adapter::AdapterKind;
use genai::chat::{
    Binary, ChatMessage, ChatOptions, ChatRequest, ChatResponseFormat, ChatRole, ChatStreamEvent,
    ContentPart, JsonSpec, MessageContent, ReasoningEffort, Tool, ToolCall as GenAiToolCall,
    ToolResponse,
};
use genai::resolver::{AuthData, Endpoint, ServiceTargetResolver};
use genai::{Client, Headers, ModelIden, ServiceTarget};
use sha2::{Digest as _, Sha256};

use crate::{
    CompletionOptions, EventSink, ModelResponse, Provider, ProviderError, ResponseFormat,
    StreamEvent, ToolSpec,
};

pub struct GenAiProvider {
    client: Client,
    http: reqwest::Client,
    pool: std::sync::Arc<KeyPool>,
    gemini_caches: tokio::sync::Mutex<std::collections::HashMap<String, GeminiCacheState>>,
    /// Explicit per-completion output cap (`mesh.max_output_tokens`). `None` uses the provider and
    /// model's native maximum; Forge never installs a smaller default implicitly.
    max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone)]
enum GeminiCacheState {
    Ready {
        name: String,
        usable_until: std::time::Instant,
    },
    RetryAfter(std::time::Instant),
}

impl Default for GenAiProvider {
    /// Route `Default` through [`GenAiProvider::new`] so the genai client is always built with our
    /// bundled-CA reqwest client. The macro-derived `Default` would instead build `genai`'s own
    /// default client, which calls `rustls-platform-verifier` and **panics** ("No CA certificates
    /// were loaded from the system") on a host without an OS trust store. Closing that landmine.
    fn default() -> Self {
        Self::new()
    }
}

impl GenAiProvider {
    pub fn new() -> Self {
        let pool = std::sync::Arc::new(KeyPool::from_config());
        Self {
            client: build_client_with(std::sync::Arc::clone(&pool)),
            http: build_reqwest_client(),
            pool,
            gemini_caches: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            max_output_tokens: None,
        }
    }

    /// Construct with a caller-supplied `genai::Client`. Used by the HTTP contract tests to
    /// point genai at a local mock server; otherwise identical to [`GenAiProvider::new`].
    pub fn with_client(client: Client) -> Self {
        Self {
            client,
            http: build_reqwest_client(),
            pool: std::sync::Arc::new(KeyPool::default()),
            gemini_caches: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            max_output_tokens: None,
        }
    }

    /// Cap the output tokens requested per completion. `0` disables the cap (provider default).
    pub fn with_max_output_tokens(mut self, cap: u32) -> Self {
        self.max_output_tokens = (cap > 0).then_some(cap);
        self
    }

    /// Create or reuse a Gemini explicit-cache resource for the stable system prompt and tools.
    /// Returns `true` only after mutating `req`/`options` to reference a live resource. Failure is
    /// deliberately soft: Gemini's normal request still runs and may receive implicit caching.
    async fn apply_gemini_explicit_cache(
        &self,
        model: &str,
        req: &mut ChatRequest,
        options: &mut ChatOptions,
        session_key: &str,
    ) -> bool {
        let Some((namespace, bare_model)) = model.split_once("::") else {
            return false;
        };
        if namespace != "gemini" {
            return false;
        }

        // A cachedContents name is scoped to the Google project behind its API key. With several
        // configured keys the request resolver intentionally rotates projects, so no one resource
        // is universally valid. Retain provider-managed implicit caching in that configuration.
        let keys = forge_config::api_keys("gemini");
        let [api_key] = keys.as_slice() else {
            return false;
        };

        let model_iden = ModelIden::new(AdapterKind::Gemini, bare_model.to_string());
        let Ok(mut config) = genai::adapter::gemini_cache_config(&model_iden, req.clone()) else {
            return false;
        };
        let config_bytes = serde_json::to_vec(&config).unwrap_or_default();
        // Gemini enforces a model-dependent minimum (commonly 1,024 tokens). Avoid a guaranteed
        // cache-create 400 for short prompts; ~4 chars/token is a conservative gate.
        if config_bytes.len() < 4_096 {
            return false;
        }

        let mut digest = Sha256::new();
        digest.update(b"forge-gemini-cache-v1\0");
        digest.update(session_key.as_bytes());
        digest.update(b"\0");
        digest.update(bare_model.as_bytes());
        digest.update(b"\0");
        digest.update(&config_bytes);
        let cache_id = digest
            .finalize()
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();

        let now = std::time::Instant::now();
        let mut caches = self.gemini_caches.lock().await;
        let name = match caches.get(&cache_id) {
            Some(GeminiCacheState::Ready { name, usable_until }) if *usable_until > now => {
                Some(name.clone())
            }
            Some(GeminiCacheState::RetryAfter(retry_after)) if *retry_after > now => None,
            _ => {
                config["model"] = serde_json::json!(format!("models/{bare_model}"));
                config["ttl"] = serde_json::json!("300s");
                config["displayName"] = serde_json::json!(format!("forge-{cache_id}"));
                // CachedContent requires at least one content part. A single whitespace seed keeps
                // the actual standing instructions in `systemInstruction` (preserving their role)
                // while satisfying the resource schema; it has no semantic payload of its own.
                config["contents"] = serde_json::json!([{
                    "role": "user",
                    "parts": [{"text": " "}],
                }]);
                let created = tokio::time::timeout(
                    std::time::Duration::from_secs(20),
                    self.http
                        .post("https://generativelanguage.googleapis.com/v1beta/cachedContents")
                        .header("x-goog-api-key", api_key)
                        .json(&config)
                        .send(),
                )
                .await;
                let name = match created {
                    Ok(Ok(response)) if response.status().is_success() => response
                        .json::<serde_json::Value>()
                        .await
                        .ok()
                        .and_then(|body| {
                            body.get("name")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        }),
                    Ok(Ok(response)) => {
                        let status = response.status();
                        let reason = response
                            .text()
                            .await
                            .map(|body| short(&body))
                            .unwrap_or_else(|_| "response body unavailable".into());
                        tracing::warn!(
                            model = bare_model,
                            %status,
                            %reason,
                            "Gemini explicit cache creation was declined; using the normal request"
                        );
                        None
                    }
                    Ok(Err(error)) => {
                        tracing::debug!(model = bare_model, %error, "Gemini cache creation failed");
                        None
                    }
                    Err(_) => {
                        tracing::debug!(model = bare_model, "Gemini cache creation timed out");
                        None
                    }
                };
                if let Some(name) = name.as_ref() {
                    caches.insert(
                        cache_id.clone(),
                        GeminiCacheState::Ready {
                            name: name.clone(),
                            // Stay comfortably inside the server-side five-minute TTL.
                            usable_until: now + std::time::Duration::from_secs(270),
                        },
                    );
                } else {
                    caches.insert(
                        cache_id.clone(),
                        GeminiCacheState::RetryAfter(now + std::time::Duration::from_secs(60)),
                    );
                }
                name
            }
        };
        drop(caches);

        let Some(name) = name else {
            return false;
        };
        // The cache resource owns these stable fields. Sending them again with `cachedContent`
        // violates Gemini's request contract; dynamic conversation messages remain in the call.
        req.system = None;
        req.messages
            .retain(|message| message.role != ChatRole::System);
        req.tools = None;
        let mut extra = options
            .extra_body
            .take()
            .unwrap_or_else(|| serde_json::json!({}));
        extra["cachedContent"] = serde_json::json!(name);
        options.extra_body = Some(extra);
        true
    }
}

/// Connect-phase timeout for the shared reqwest client (DNS + TCP + TLS only). See
/// [`build_reqwest_client`] — short because connecting should be fast, and it never truncates a long
/// streaming body (that's response-read time, which this deliberately does not bound).
const CONNECT_PHASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Hard ceiling on a single model-discovery network call (`/v1/models`, genai `all_model_names`).
/// The shared client has NO request-level timeout (it would cut off long streaming turns), so a hung
/// `/v1/models` load balancer would otherwise stall catalog refresh / startup indefinitely. Bound it
/// here instead — generous, well above any healthy listing response, so it's a backstop, not the
/// primary per-provider budget the discovery loop already applies.
const DISCOVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Wrap a discovery future in [`DISCOVERY_TIMEOUT`], mapping an elapse to a retryable
/// [`ProviderError::Unavailable`] so a stalled `/v1/models` is skipped instead of hanging the caller.
/// Bounds the WHOLE future (connect + send + body read), which a client-level `.timeout()` can't do
/// without also truncating legitimate long streaming turns — hence this targeted wrapper.
async fn with_discovery_timeout<T>(
    what: &str,
    fut: impl std::future::Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    match tokio::time::timeout(DISCOVERY_TIMEOUT, fut).await {
        Ok(r) => r,
        Err(_) => Err(ProviderError::Unavailable(format!(
            "{what} timed out after {}s",
            DISCOVERY_TIMEOUT.as_secs()
        ))),
    }
}

/// List the models a provider currently offers, as Forge `provider::model` ids, by querying the
/// provider's models endpoint via genai (`all_model_names`). Used by the auto-discovery mesh to
/// build a live catalog of usable models (docs/features/mesh-routing.md). The provider's
/// key + endpoint are resolved by genai from the environment. Providers genai can't list (no
/// native adapter, e.g. `cerebras`) return an error and are simply skipped by the caller.
pub async fn list_models(namespace: &str) -> Result<Vec<String>, ProviderError> {
    let kind = AdapterKind::from_lower_str(normalize_namespace(namespace))
        .ok_or_else(|| ProviderError::Request(format!("no genai adapter for `{namespace}`")))?;
    // Bounded so a hung listing endpoint can't stall startup even if a caller forgets its own budget.
    let names = with_discovery_timeout("model listing", async {
        Client::builder()
            .with_reqwest(build_reqwest_client())
            .build()
            .all_model_names(kind, None)
            .await
            // Classify instead of collapsing to `Request`: a listing rejected with 401/403 means
            // the stored credential is bad, and callers (doctor) must be able to tell that apart
            // from a provider that simply has no usable listing endpoint.
            .map_err(|e| error_policy::classify_genai_error(&e))
    })
    .await?;
    // Re-namespace with Forge's provider name (so `openrouter` stays `openrouter::…`).
    Ok(names
        .into_iter()
        .map(|n| format!("{namespace}::{n}"))
        .collect())
}

/// List a custom OpenAI-compatible provider's models **live** via its `/v1/models` endpoint (the
/// standard OpenAI models route). Works for ANY provider in `forge_config::CUSTOM_OPENAI_PROVIDERS`
/// — current or future — with no per-provider code: the endpoint and key env var come from the
/// registry row. genai has no SDK adapter for these providers (so [`list_models`] can't enumerate
/// them), but their OpenAI-compatible `models` endpoint returns the full catalog the key can reach,
/// so the mesh sees every model instead of a hand-seeded few. Returns `(provider::id, display_name)`
/// pairs — the `display_name` is the provider's human label when it publishes one (`None`
/// otherwise), so a provider whose ids are opaque plan slots (Kimi Code: `k3`, `kimi-for-coding`)
/// can still be shown by the model it actually is. Clearly non-chat ids (embedding / reranking) are
/// dropped — they can't serve chat completions and would only add dead weight and failover churn —
/// as is any model whose published `output_modality` has no text in it (InferHub's image models).
pub async fn list_custom_models(namespace: &str) -> Result<Vec<CustomModel>, ProviderError> {
    let cp = forge_config::custom_provider(namespace)
        .ok_or_else(|| ProviderError::Request(format!("`{namespace}` is not a custom provider")))?;
    // A keyless local server (LM Studio / llama.cpp / vLLM with no auth) has no key — send a
    // placeholder bearer it ignores, so its `/v1/models` is still enumerable. Keyed providers use
    // their real key (env or keyring).
    let key = match forge_config::api_key(namespace) {
        Ok(k) if !k.is_empty() => k,
        _ => LOCAL_PLACEHOLDER_KEY.to_string(),
    };
    list_custom_models_at(namespace, cp.endpoint, &key).await
}

/// HTTP seam for custom-provider discovery. Kept separate from registry/keyring lookup so the
/// authenticated `/models` contract can be verified against a loopback server without changing
/// process-global provider configuration or exposing a real credential.
async fn list_custom_models_at(
    namespace: &str,
    endpoint: &str,
    key: &str,
) -> Result<Vec<CustomModel>, ProviderError> {
    let url = format!("{endpoint}models");
    // Bound the whole call so a hung load balancer can't stall catalog refresh / startup.
    with_discovery_timeout(&format!("{namespace} `/models` listing"), async move {
        let resp = build_reqwest_client()
            .get(&url)
            .bearer_auth(key)
            .send()
            .await
            .map_err(|e| ProviderError::Request(e.to_string()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            // The provider's own sentence ("This API key has expired") is what tells an expired key
            // from a revoked one; bounded so a HTML error page cannot flood a status line.
            let body = resp.text().await.unwrap_or_default();
            let body: String = body.trim().chars().take(300).collect();
            let message = if body.is_empty() {
                format!("{namespace} `/models` returned HTTP {status}")
            } else {
                format!("{namespace} `/models` returned HTTP {status}: {body}")
            };
            if status == reqwest::StatusCode::PAYMENT_REQUIRED {
                return Err(ProviderError::Capability(format!(
                    "{message} (payment required)"
                )));
            }
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                return Err(ProviderError::Auth(message));
            }
            return Err(ProviderError::Request(message));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Request(e.to_string()))?;
        let data = body.get("data").and_then(|d| d.as_array()).ok_or_else(|| {
            ProviderError::Request(format!("{namespace} `/models`: no `data` array"))
        })?;
        Ok(data
            .iter()
            .filter_map(|m| CustomModel::from_listing(namespace, m))
            .collect())
    })
    .await
}

/// Whether `namespace` has a genai adapter that can LIST its models (i.e. [`list_models`] can work).
/// Some providers are completion-only: Cerebras has no native adapter and is reached via the
/// custom service-target resolver in [`build_client`], so it answers completions fine but cannot be
/// enumerated. The caller uses this to skip such providers in auto-discovery WITHOUT logging a
/// scary "discovery failed — check your key" warning (the key is fine; they're just config-only).
pub fn is_discoverable(namespace: &str) -> bool {
    // Enterprise gateways have a genai adapter (so they route) but no usable model-LISTING endpoint
    // for our flow — Bedrock/Vertex want pinned deployment ids and per-account model access, and
    // genai can't enumerate them. Treat them like Cerebras: completion-only, skipped quietly in
    // discovery (users pin `bedrock::…`/`vertex::…` ids) instead of logging a false "check your key".
    if NON_LISTABLE_NATIVE.contains(&namespace) {
        return false;
    }
    AdapterKind::from_lower_str(normalize_namespace(namespace)).is_some()
}

/// Native providers genai can ROUTE to but not LIST (no enumerable models endpoint for our flow).
const NON_LISTABLE_NATIVE: &[&str] = &["bedrock", "vertex"];

/// Bearer token sent to keyless local OpenAI-compatible servers (LM Studio / llama.cpp / vLLM that
/// require no auth). They ignore it; genai's OpenAI adapter just needs *some* credential present.
const LOCAL_PLACEHOLDER_KEY: &str = "forge-local";

/// Build a `reqwest::Client` with Mozilla's bundled root CAs (`webpki-root-certs`) as the sole
/// trust store. This makes HTTPS independent of the OS certificate store so it works even on bare
/// containers that have no `ca-certificates` package installed.
/// A general-purpose `reqwest::Client` that trusts Mozilla's bundled root CAs, so outbound HTTPS
/// works even on bare containers without the `ca-certificates` package. Use this instead of
/// `reqwest::Client::new()` anywhere in Forge — `Client::new()` builds with the OS trust store and
/// **panics** internally on a system that has none.
pub fn bundled_http_client() -> reqwest::Client {
    build_reqwest_client()
}

/// The conversation id sent as `x-opencode-session`, and the identity sent as `User-Agent`.
///
/// OpenCode Go asked (2026-09-04, with a 09/06 enforcement date) for two things Forge was not
/// sending: a `User-Agent` — its dashboard listed our traffic as "Unknown client", because
/// `reqwest` sends none by default — and `x-opencode-session`, one stable id per conversation,
/// which it uses to optimise routing. Requests missing the header may start erroring on 09/06.
///
/// Scope is deliberately the whole HTTP client rather than the OpenCode branch of the service
/// resolver: `default_headers` is the one hook genai exposes that survives every adapter, and both
/// headers are safe to send everywhere. A `User-Agent` is expected of any HTTP client, and
/// `x-opencode-session` is an `x-`-prefixed vendor header that other providers ignore. Putting it
/// in the resolver instead would mean `AuthData::RequestOverride`, which replaces the URL as well —
/// and OpenCode's URL varies per model (`/responses` vs `/chat/completions`), so that path would
/// have to rebuild routing logic the adapter already owns.
static CONVERSATION_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Seed the conversation id from the session this process is driving. Idempotent and first-wins:
/// the id must be STABLE for the conversation, so a later call (a `/new` inside the same process,
/// say) must not renumber traffic that is already in flight under the first id.
///
/// Callers that know the session id should call this before the first provider request. Anything
/// that does not is still covered: [`conversation_id`] falls back to a per-process random id, which
/// for an interactive chat is one conversation anyway.
pub fn set_conversation_id(id: &str) {
    if !id.is_empty() {
        let _ = CONVERSATION_ID.set(id.to_string());
    }
}

/// The stable conversation id for this process, seeding a random one if nothing set it.
pub fn conversation_id() -> &'static str {
    // No uuid dependency here: a monotonic-clock + pid pair is unique per process, which is all a
    // fallback conversation id needs to be.
    CONVERSATION_ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        format!("forge-{}-{nanos:x}", std::process::id())
    })
}

/// `forge/<version>` — enough for a provider to tell what is calling it, with no host, user, or
/// workspace detail. Deliberately not the OS/arch string a browser would send: the provider asked
/// to identify the tool, not to fingerprint the machine.
fn forge_user_agent() -> String {
    format!("forge/{}", env!("CARGO_PKG_VERSION"))
}

fn provider_default_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(value) = reqwest::header::HeaderValue::from_str(&forge_user_agent()) {
        headers.insert(reqwest::header::USER_AGENT, value);
    }
    if let Ok(value) = reqwest::header::HeaderValue::from_str(conversation_id()) {
        headers.insert("x-opencode-session", value);
    }
    headers
}

fn build_reqwest_client() -> reqwest::Client {
    let certs = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok());
    reqwest::Client::builder()
        .default_headers(provider_default_headers())
        .tcp_nodelay(true)
        .gzip(true)
        .pool_max_idle_per_host(4)
        // Connect-only timeout: bounds DNS + TCP + TLS so a dead/hung load balancer can't wedge a
        // request at the connect phase forever. This is SAFE for long streaming turns — it caps only
        // connection establishment, NOT the response body read, so a 10-minute generation is never
        // truncated. (A whole-request `.timeout()` WOULD truncate streams, so we deliberately don't
        // set one here; discovery calls are bounded separately by `with_discovery_timeout`.)
        .connect_timeout(CONNECT_PHASE_TIMEOUT)
        .http2_keep_alive_interval(Some(std::time::Duration::from_secs(20)))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .http2_adaptive_window(true)
        .tls_certs_only(certs)
        .build()
        .expect("failed to build reqwest client with bundled CA certificates")
}

/// Build the genai client with a custom-endpoint resolver for OpenAI-compatible providers genai has
/// no native adapter for — every entry in `forge_config::CUSTOM_OPENAI_PROVIDERS` (Cerebras, NVIDIA
/// NIM, SambaNova, Mistral, …). genai keeps the full `provider::…` string as the model name (unknown
/// namespace → Ollama fallback), so the resolver detects the namespace, strips it, and retargets the
/// OpenAI adapter at the registered endpoint + key. All native namespaces
/// (groq/gemini/cohere/open_router/opencode_go/github_copilot/mimo/minimax/…) pass through unchanged.
/// Round-robin pool of API keys per provider, snapshotted from config at client-build time. It
/// powers multi-key rotation: with several keys for one provider, requests round-robin across them
/// to multiply a free tier's per-key rate limit and to fail over within the provider on a 429 (the
/// retry lands on the next key). Rotation engages ONLY for providers with ≥2 keys — with a single
/// key [`KeyPool::next`] returns `None` and the genai env-resolved default is used unchanged, so
/// single-key (and paid, cache-sensitive) providers are unaffected.
#[derive(Default)]
pub(crate) struct KeyPool {
    providers: std::collections::HashMap<String, (Vec<String>, std::sync::atomic::AtomicUsize)>,
}

impl KeyPool {
    /// Snapshot every keyed provider that has ≥2 configured keys.
    fn from_config() -> Self {
        let mut providers = std::collections::HashMap::new();
        for p in forge_config::known_key_providers() {
            let keys = forge_config::api_keys(p);
            if keys.len() >= 2 {
                providers.insert(
                    p.to_string(),
                    (keys, std::sync::atomic::AtomicUsize::new(0)),
                );
            }
        }
        Self { providers }
    }

    /// The next key for `provider` (round-robin), or `None` when it has <2 keys (no rotation).
    fn next(&self, provider: &str) -> Option<String> {
        let (keys, cursor) = self.providers.get(provider)?;
        let i = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % keys.len();
        Some(keys[i].clone())
    }

    /// Whether `provider` has ≥2 keys and therefore supports intra-provider key rotation.
    pub(crate) fn has_rotation(&self, provider: &str) -> bool {
        self.providers.contains_key(provider)
    }
}

pub(crate) fn build_client() -> Client {
    build_client_with(std::sync::Arc::new(KeyPool::from_config()))
}

/// Build the genai client with a key-rotation `pool` captured by the service-target resolver. Azure
/// config is read from the loaded config (`[providers.azure]`).
pub(crate) fn build_client_with(pool: std::sync::Arc<KeyPool>) -> Client {
    build_client_full(pool, forge_config::azure_provider().cloned())
}

/// Build the Azure OpenAI [`ServiceTarget`]: retarget genai's OpenAI adapter (so the request BODY is
/// standard OpenAI chat-completions — tool calls included) at Azure's deployment-scoped URL with an
/// `api-key` header, via a per-request `AuthData::RequestOverride`. genai's `exec_chat`/`exec_chat_stream`
/// replace the adapter's URL+headers with these, so `api-version` (query) and `api-key` (header) —
/// neither expressible through the standard OpenAI resolver — are honored. The deployment name is the
/// body `model`; Azure routes by the URL deployment regardless.
pub(crate) fn azure_service_target(
    azure: &AzureProvider,
    deployment: &str,
    key: &str,
) -> ServiceTarget {
    let url = azure.chat_completions_url(deployment);
    ServiceTarget {
        // Unused once `RequestOverride` replaces the URL, but `ServiceTarget` requires an endpoint.
        endpoint: Endpoint::from_owned(url.clone()),
        auth: AuthData::RequestOverride {
            url,
            headers: Headers::from(vec![("api-key".to_string(), key.to_string())]),
        },
        model: ModelIden::new(AdapterKind::OpenAI, deployment.to_string()),
    }
}

/// Build the genai client with the key-rotation `pool` and an optional resolved Azure provider,
/// both captured by the service-target resolver. Split from [`build_client_with`] so tests can inject
/// an Azure provider pointing at a mock HTTP server without touching global config.
pub(crate) fn build_client_full(
    pool: std::sync::Arc<KeyPool>,
    azure: Option<AzureProvider>,
) -> Client {
    let resolver = ServiceTargetResolver::from_resolver_fn(
        move |st: ServiceTarget| -> Result<ServiceTarget, genai::resolver::Error> {
            resolve_service_target(st, &pool, azure.as_ref()).map(route_via_headroom)
        },
    );
    Client::builder()
        .with_reqwest(build_reqwest_client())
        .with_service_target_resolver(resolver)
        .build()
}

/// The provider-specific retarget (Azure, custom OpenAI-compatible endpoints, ollama's `/v1`,
/// key rotation) — everything that decides WHERE a model is called before Headroom, if active,
/// decides how the request gets there.
fn resolve_service_target(
    st: ServiceTarget,
    pool: &KeyPool,
    azure: Option<&AzureProvider>,
) -> Result<ServiceTarget, genai::resolver::Error> {
    {
        {
            // Azure OpenAI (`azure::<deployment>`): genai has no Azure adapter and the deployment URL +
            // `api-version` query + `api-key` header don't fit the standard OpenAI resolver, so build a
            // per-request override. Key precedence mirrors the custom branch: rotated pool key > env var.
            if let Some(azure) = azure.as_ref() {
                if st.model.model_name.namespace_is(forge_config::AZURE_NS) {
                    let deployment = st.model.model_name.namespace_and_name().1.to_string();
                    let key = pool
                        .next(forge_config::AZURE_NS)
                        .or_else(|| std::env::var(&azure.env_var).ok().filter(|k| !k.is_empty()))
                        .unwrap_or_default();
                    return Ok(azure_service_target(azure, &deployment, &key));
                }
            }
            // Custom OpenAI-compatible providers (no native genai adapter): genai keeps the full
            // `provider::model` string as the model name (unknown namespace → Ollama fallback), so
            // detect the namespace, strip it, and retarget the OpenAI adapter at the registered
            // endpoint + key. One match drives Cerebras, NVIDIA NIM, SambaNova, Mistral, … — adding
            // a provider is a row in `forge_config::CUSTOM_OPENAI_PROVIDERS`, no code change here.
            // A rotated key (≥2 configured) is substituted; otherwise the env default is used.
            for cp in forge_config::custom_providers() {
                if st.model.model_name.namespace_is(cp.namespace) {
                    let bare = st.model.model_name.namespace_and_name().1.to_string();
                    // Auth precedence: a rotated key (≥2 configured) > the provider's env var when
                    // set (genai reads it — fast, no keyring in the hot path; keyring keys are copied
                    // to env by `inject_provider_keys` at startup) > a placeholder for keyless local
                    // servers (LM Studio / llama.cpp / vLLM) so they still route. `env_var` is empty
                    // for runtime-registered keyless providers.
                    let auth = if let Some(key) = pool.next(cp.namespace) {
                        AuthData::from_single(key)
                    } else if !cp.env_var.is_empty()
                        && std::env::var(cp.env_var)
                            .map(|v| !v.is_empty())
                            .unwrap_or(false)
                    {
                        AuthData::from_env(cp.env_var)
                    } else {
                        AuthData::from_single(LOCAL_PLACEHOLDER_KEY)
                    };
                    // OpenCode Zen serves the same per-model wire formats as OpenCode Go
                    // (muse-*/gpt-*/grok-* answer only on `/responses`; chat/completions is an
                    // instant 500). The Go adapter already carries that matrix and honours a
                    // custom base URL, so Zen borrows it for exactly those models.
                    let kind = if cp.namespace == "opencode"
                        && genai::opencode_go::is_responses_model(&bare)
                    {
                        AdapterKind::OpenCodeGo
                    } else {
                        AdapterKind::OpenAI
                    };
                    return Ok(ServiceTarget {
                        endpoint: Endpoint::from_owned(cp.endpoint.to_string()),
                        auth,
                        model: ModelIden::new(kind, bare),
                    });
                }
            }
            // Route `ollama::` through ollama's OpenAI-compatible endpoint instead of genai's
            // native Ollama adapter. The native path leaves tool calls from models that emit
            // Hermes/Qwen-style `<tool_call>…</tool_call>` XML (e.g. qwen3-coder) unparsed — they
            // leak into message text and the turn dead-ends with "empty response". Ollama's `/v1`
            // server parses those into structured tool_calls, so the OpenAI adapter drives them
            // correctly. ollama ignores the bearer token; a placeholder satisfies the adapter.
            // genai recognises `ollama` as a native adapter and strips the namespace, so match on
            // the resolved adapter kind (not the namespace, which is gone by here).
            if st.model.adapter_kind == AdapterKind::Ollama {
                let bare = st.model.model_name.namespace_and_name().1.to_string();
                let host = std::env::var("OLLAMA_HOST")
                    .unwrap_or_else(|_| "http://localhost:11434".into());
                return Ok(ServiceTarget {
                    endpoint: Endpoint::from_owned(ollama_v1_endpoint(&host)),
                    auth: AuthData::from_single("ollama"),
                    model: ModelIden::new(AdapterKind::OpenAI, bare),
                });
            }
            // Native-adapter providers (groq/gemini/openai/…): genai has already set
            // `auth = FromEnv(<default var>)`. Recover the Forge provider from that env-var name and,
            // if it has ≥2 keys, substitute the next rotated key. Single-key providers fall through
            // unchanged (cache locality preserved).
            let rotated = match &st.auth {
                AuthData::FromEnv(var) => {
                    forge_config::provider_for_env_var(var).and_then(|p| pool.next(p))
                }
                _ => None,
            };
            if let Some(key) = rotated {
                return Ok(ServiceTarget {
                    auth: AuthData::from_single(key),
                    ..st
                });
            }
            Ok(st)
        }
    }
}

/// Send `st` through the Headroom proxy when routing is active (`forge_config::headroom_route`).
///
/// OpenAI-wire adapters (native and custom) become a `RequestOverride` at the proxy's
/// `/v1/chat/completions` carrying the bearer key and the real upstream in `x-headroom-base-url`;
/// Anthropic and Gemini only need their endpoint swapped, since the proxy forwards those wire
/// formats to their canonical hosts itself. A target whose key cannot be materialised here
/// (`RequestOverride`/`None` auth, or an unset env var) goes direct rather than half-routed, and
/// so do Responses-API adapters and everything else the proxy does not speak.
pub(crate) fn route_via_headroom(st: ServiceTarget) -> ServiceTarget {
    let Some(proxy) = forge_config::headroom_route() else {
        return st;
    };
    route_via_headroom_at(st, proxy)
}

fn route_via_headroom_at(st: ServiceTarget, proxy: &str) -> ServiceTarget {
    use genai::adapter::AdapterKind as K;
    match st.model.adapter_kind {
        K::OpenAI
        | K::Groq
        | K::Fireworks
        | K::Together
        | K::Nebius
        | K::Xai
        | K::DeepSeek
        | K::Moonshot
        | K::Mimo
        | K::Aihubmix
        | K::OpenRouter
        | K::MiniMax
        | K::Zai => {
            let key = match &st.auth {
                AuthData::Key(k) => k.clone(),
                AuthData::FromEnv(var) => match std::env::var(var) {
                    Ok(k) if !k.is_empty() => k,
                    _ => return st,
                },
                _ => return st,
            };
            let upstream = st.endpoint.base_url().trim_end_matches('/').to_string();
            let url = format!("{proxy}/v1/chat/completions");
            let headers = Headers::from(vec![
                ("Authorization".to_string(), format!("Bearer {key}")),
                ("x-headroom-base-url".to_string(), upstream),
            ]);
            ServiceTarget {
                endpoint: Endpoint::from_owned(format!("{proxy}/v1/")),
                auth: AuthData::RequestOverride { url, headers },
                model: st.model,
            }
        }
        K::Anthropic => ServiceTarget {
            endpoint: Endpoint::from_owned(format!("{proxy}/v1/")),
            ..st
        },
        K::Gemini => ServiceTarget {
            endpoint: Endpoint::from_owned(format!("{proxy}/v1beta/")),
            ..st
        },
        _ => st,
    }
}

/// Build ollama's OpenAI-compatible base URL from an `OLLAMA_HOST` value. The host is often bare
/// (`127.0.0.1:11434`) or lacks the trailing `/v1/`; genai needs a full, scheme-qualified URL.
fn ollama_v1_endpoint(host: &str) -> String {
    let host = if host.starts_with("http") {
        host.to_string()
    } else {
        format!("http://{host}")
    };
    format!("{}/v1/", host.trim_end_matches('/'))
}

/// Forge model ids are `"provider::model"`. genai 0.6 resolves the adapter from a
/// `namespace::name` prefix directly (its namespace table covers anthropic, openai, gemini,
/// xai, deepseek, ollama, open_router, …), so we pass the namespaced form straight through
/// rather than stripping it — that selects the right adapter (and its endpoint + default
/// API-key env var) explicitly instead of relying on name inference. The only fix-up is
/// Forge's `openrouter` alias → genai's `open_router` namespace. A model with no `::` is
/// passed verbatim (genai falls back to name inference).
pub(crate) fn to_genai_model(model: &str) -> String {
    match model.split_once("::") {
        Some((prefix, name)) => format!("{}::{}", normalize_namespace(prefix), name),
        None => model.to_string(),
    }
}

/// Map a Forge provider prefix to the namespace genai expects. Identity for everything except
/// `openrouter` → genai's `open_router`, and `bedrock` → genai's `bedrock_api` (the Bearer-token
/// AWS Bedrock Converse adapter; the SigV4 variant is `bedrock_sigv4`, not wired here). `vertex`
/// matches genai's namespace as-is.
fn normalize_namespace(prefix: &str) -> &str {
    match prefix {
        "openrouter" => "open_router",
        "bedrock" => "bedrock_api",
        other => other,
    }
}

/// Whether this model's API rejects a follow-up request that omits the assistant's
/// `reasoning_content`.
///
/// DeepSeek's models are thinking-mode-only and enforce the echo: without the field the next
/// request fails with `The reasoning_content in the thinking mode must be passed back to the API`,
/// which made every tool-using turn impossible while plain replies worked. Verified against the
/// live API (2026-09-10): omitting the field errors, an EMPTY string is accepted, and the real
/// reasoning is accepted — so the field's presence is what matters, not its content. That matters
/// because a reply that calls a tool does not always stream any reasoning to capture.
///
/// Kimi Code advertises the same thinking-only contract (`supports_thinking_type: "only"` in its
/// `/models` listing, read 2026-09-14) and takes the same echo.
fn requires_reasoning_echo(model: &str) -> bool {
    model.starts_with("deepseek::") || model.starts_with("kimi::")
}

/// Whether this provider's API rejects `reasoning_content` on an assistant message.
///
/// Groq answers the second request of any tool turn with `'messages.N' : property
/// 'reasoning_content' is unsupported` (weekly e2e, 2026-11-02). Deny-list rather than allow-list:
/// genai's shared OpenAI serializer emits the field for every OpenAI-compatible adapter (OpenAI,
/// Groq, Fireworks, Together, Nebius, xAI, DeepSeek, Moonshot, MiMo, Aihubmix, OpenRouter, Zai,
/// BigModel, Aliyun, OpenCode Zen, custom gateways), and the field has always been sent to all of
/// them. Only Groq is confirmed to reject it; the rest either need it or are unverified, so an
/// allow-list would silently drop it from providers that rely on it (MiMo, Zai, Zen/OpenRouter
/// routes to thinking models, custom gateways). Add a provider here once it is shown to reject it.
fn rejects_reasoning_echo(model: &str) -> bool {
    model.starts_with("groq::")
}

/// The request transcript for `model`: captured reasoning goes back to providers that take it and
/// is dropped for those that reject it.
fn genai_messages_for(model: &str, messages: &[Message], opts_echo: bool) -> Vec<ChatMessage> {
    if rejects_reasoning_echo(model) {
        let stripped: Vec<Message> = messages
            .iter()
            .cloned()
            .map(|mut m| {
                m.reasoning = None;
                m
            })
            .collect();
        return to_genai_messages(&stripped, false);
    }
    to_genai_messages(messages, requires_reasoning_echo(model) || opts_echo)
}

/// Whether this model's API takes `tool_choice: "required"`.
///
/// Kimi Code verified live (2026-09-16): K3 on a session that kept announcing its next step and
/// stopping called a tool on 12 of 12 streamed requests with it, against 2 of 6 without. Other
/// providers stay off until checked — some reject the value, and DeepSeek's thinking mode
/// documents no support for it.
fn accepts_required_tool_choice(model: &str) -> bool {
    model.starts_with("kimi::")
}

/// Moonshot's Partial Mode: a trailing assistant message whose `reasoning_content` seeds the start
/// of the model's thinking, flagged `partial: true`.
///
/// Opt-in per provider via `[reasoning_prefill]`, and off unless configured: the flag is only
/// understood by providers implementing Partial Mode, and seeding a thought changes how the model
/// reasons, so it is never applied on the user's behalf. Skipped for structured-output requests,
/// which the API warns against mixing with Partial Mode.
///
/// Takes the seed rather than reading config, so the rule stays a pure function.
fn partial_prefill(seed: Option<&str>, opts: &CompletionOptions) -> Option<ChatMessage> {
    if opts.response_format.is_some() {
        return None;
    }
    let seed = seed.map(str::trim).filter(|s| !s.is_empty())?;
    Some(
        ChatMessage::assistant("")
            .with_reasoning_content(Some(seed.to_string()))
            .with_partial(true),
    )
}

fn to_genai_messages(messages: &[Message], echo_reasoning: bool) -> Vec<ChatMessage> {
    let messages = crate::system_placement::place_system_messages(messages);
    let last_image_turn = crate::system_placement::last_image_turn(&messages);
    let mut out = Vec::with_capacity(messages.len());
    for (i, m) in messages.iter().enumerate() {
        match m.role {
            Role::System => out.push(ChatMessage::system(m.content.clone())),
            Role::User if m.images.is_empty() || Some(i) != last_image_turn => {
                out.push(ChatMessage::user(m.content.clone()))
            }
            Role::User => {
                // Multimodal user turn: text part (if any) followed by each image as a binary part.
                let mut parts: Vec<ContentPart> = Vec::new();
                if !m.content.is_empty() {
                    parts.push(ContentPart::from_text(m.content.clone()));
                }
                for img in &m.images {
                    parts.push(ContentPart::Binary(Binary::from_base64(
                        img.media_type.clone(),
                        img.data_base64.clone(),
                        None,
                    )));
                }
                out.push(ChatMessage::user(MessageContent::from_parts(parts)));
            }
            Role::Assistant => {
                // Thinking-mode APIs want the reply's own reasoning back verbatim, attached to the
                // message the reasoning produced. When the reply called tools that is the tool-call
                // message — and it is the case that matters, because a tool call with no prose
                // would otherwise carry no reasoning at all and DeepSeek rejects the next request.
                // genai renders this as the `ContentPart::ReasoningContent` its adapters serialize
                // to `reasoning_content`. Not every provider tolerates it (Groq rejects the request),
                // so `genai_messages_for` strips the reasoning before this runs for those.
                let reasoning_rides_on_calls = !m.tool_calls.is_empty();
                // `Some("")` where the API demands the field but the reply streamed no reasoning:
                // presence is what DeepSeek checks, and a tool-calling reply often has none.
                let reasoning = m
                    .reasoning
                    .clone()
                    .or_else(|| echo_reasoning.then(String::new));
                if !m.content.is_empty() {
                    let assistant = ChatMessage::assistant(m.content.clone());
                    // A reply with both prose and tool calls becomes TWO assistant messages here,
                    // and DeepSeek checks the field on every assistant message in the transcript —
                    // so when the API demands the echo, both carry it. The real reasoning still
                    // rides with the calls; the prose message gets an empty field, which the API
                    // accepts (verified live).
                    out.push(if reasoning_rides_on_calls {
                        if echo_reasoning {
                            assistant.with_reasoning_content(Some(String::new()))
                        } else {
                            assistant
                        }
                    } else {
                        assistant.with_reasoning_content(reasoning.clone())
                    });
                }
                if !m.tool_calls.is_empty() {
                    let calls: Vec<GenAiToolCall> = m
                        .tool_calls
                        .iter()
                        .map(|c| GenAiToolCall {
                            call_id: c.id.clone(),
                            fn_name: c.name.clone(),
                            fn_arguments: c.args.clone(),
                            thought_signatures: None,
                        })
                        .collect();
                    out.push(ChatMessage::from(calls).with_reasoning_content(reasoning.clone()));
                }
            }
            Role::Tool => {
                let id = m.tool_call_id.clone().unwrap_or_default();
                out.push(ChatMessage::from(ToolResponse::new(id, m.content.clone())));
            }
        }
    }
    out
}

/// Mark Anthropic/OpenAI prompt-cache breakpoints on the stable prefix of the transcript: the
/// system message (system prompt + persona) and the final message (the whole conversation up to
/// this turn). On the next turn that prefix is read from cache instead of re-billed at full input
/// price — the single biggest cost lever for a long agent loop. Providers without prompt caching
/// (and sub-threshold prefixes, e.g. Anthropic's 1024-token minimum) silently ignore the hint, so
/// this is always safe to set.
fn to_genai_tool(spec: &ToolSpec) -> Tool {
    Tool::new(spec.name.clone())
        .with_description(spec.description.clone())
        .with_schema(spec.schema.clone())
}

/// How long to wait for the model to start responding before treating it as down.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Per-chunk backstop for a *genuinely* hung stream on the direct/probe paths that do not wrap the
/// call in forge-core's `stream_with_idle_timeout`. The real per-turn governor is that outer
/// timeout: it is configurable (`config.mesh.stream_idle_timeout_secs`), tool-aware (it doubles
/// while a tool legitimately runs), and it resets on every streamed event. This must therefore sit
/// well ABOVE the outer's largest effective value, or it would pre-empt it and kill a stream the
/// outer would have kept — which is exactly what a hardcoded 90s did to long reasoning bursts on
/// large-context sessions (killed a working stream → transient failover → full re-do).
const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Build the retryable error for a connect/stream stall (so the mesh fails over).
fn stall_error(what: &str, after: std::time::Duration) -> ProviderError {
    ProviderError::Unavailable(format!("{what} (no data for {}s)", after.as_secs()))
}

/// Collapse a provider error to a short, single-line message — providers (esp. Gemini) return
/// a multi-line JSON body that would otherwise flood the TUI / logs. Keeps the first line, caps
/// length, strips the noisy `Body: {…}` tail.
fn short(s: &str) -> String {
    let head = s.split("\nBody:").next().unwrap_or(s);
    let line = head.lines().next().unwrap_or(head).trim();
    let line = line
        .strip_prefix("Web stream error for model ")
        .unwrap_or(line);
    if line.chars().count() > 160 {
        let cut: String = line.chars().take(157).collect();
        format!("{cut}…")
    } else {
        line.to_string()
    }
}

/// Map a `genai::Error` to a classified [`ProviderError`] so the mesh can decide whether to
/// bench the model + fail over (429 / 5xx / auth) or fail the turn (everything else). Uses the
/// typed `StatusCode`/`HeaderMap` where genai exposes them (`HttpError`, `WebModelCall`); for
/// the *streaming* path Forge uses, genai only carries a string, so we scan it. Messages are
/// shortened (`short`) so a multi-line JSON body never reaches the UI.
mod error_policy;
mod gateway_route;
pub use error_policy::falls_back_to_local_ollama;
use error_policy::*;
use gateway_route::*;
mod bedrock_error;
mod model_quirks;
mod usage;
pub(crate) use model_quirks::embed_failure_is_final;
use model_quirks::{opencode_go_wrong_endpoint, qwencloud_thinking_budget};
use usage::{is_phantom_truncation, normalize_usage};

#[async_trait]
impl Provider for GenAiProvider {
    async fn complete(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_event: &mut EventSink<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        self.complete_with(
            model,
            messages,
            tools,
            &CompletionOptions::default(),
            on_event,
        )
        .await
    }

    async fn complete_with(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        opts: &CompletionOptions,
        on_event: &mut EventSink<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let mut output_spent = 0u64;
        let mut repeat_attempts = 0usize;
        let mut empty_attempts = 0usize;
        loop {
            let mut repeated = false;
            let mut resp = self
                .complete_attempt(model, messages, tools, opts, on_event, &mut repeated)
                .await
                .map_err(|e| explain_unrecognized_model(model, e))?;
            // Input stays the last attempt's: it is the live context size the gauge shows.
            resp.usage.output_tokens += output_spent;
            let note = if repeated
                && resp.tool_calls.is_empty()
                && repeat_attempts < MAX_REPEAT_RESAMPLES
            {
                repeat_attempts += 1;
                tracing::warn!(
                    model,
                    attempt = repeat_attempts,
                    "reply cut for repetition; resampling"
                );
                "\n[the provider cut this reply because it was repeating itself — asking again]\n"
            } else if crate::wire_params::is_empty_agent_reply(&resp, !tools.is_empty())
                && empty_attempts < MAX_EMPTY_RESAMPLES
            {
                empty_attempts += 1;
                tracing::warn!(model, "empty reply with tools on offer; resampling");
                "\n[the provider returned an empty reply — asking again]\n"
            } else {
                return Ok(resp);
            };
            output_spent = resp.usage.output_tokens;
            on_event(StreamEvent::Reasoning(note.to_string()));
        }
    }
}

/// Fresh samples asked for when the provider ends a reply for repeating itself.
///
/// Kimi's API ends a degenerate generation with `finish_reason: "repeat"`, typically after
/// thousands of reasoning tokens and no text or tool call. Forge used to take that as an ordinary
/// empty answer and nudge, with the looping reply now part of the prompt. Replaying the same
/// request instead gives a fresh sample (seen 2026-09-16: 1 of 6 identical requests hit it).
const MAX_REPEAT_RESAMPLES: usize = 2;

/// Fresh samples asked for when a reply to a tool-offering request carries neither text nor a tool
/// call. The agent loop answers that with a visible "your last response was empty" nudge, a stored
/// empty message and, after two, a benched model — all for what is usually a one-off blank
/// completion (75 in 60 days of live use, mostly Kimi). One silent retry of the identical request
/// costs a call and keeps the transcript clean; a model that is blank twice still reaches the
/// nudge path, which is the right place to judge it.
const MAX_EMPTY_RESAMPLES: usize = 1;

impl GenAiProvider {
    async fn complete_attempt(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        opts: &CompletionOptions,
        on_event: &mut EventSink<'_>,
        repeated: &mut bool,
    ) -> Result<ModelResponse, ProviderError> {
        let model_name = to_genai_model(model);

        let mut genai_messages = genai_messages_for(&model_name, messages, opts.echo_reasoning);
        // Opt-in per provider (`[reasoning_prefill]`); absent for every provider by default.
        // Keyed on Forge's namespace, which is what `[reasoning_prefill]` names: genai's differs for
        // some providers (`bedrock` is `bedrock_api` by now), and the entry silently never applied.
        let prefill_seed = model
            .split_once("::")
            .and_then(|(provider, _)| forge_config::reasoning_prefill_for(provider));
        // The seed is written for the agent loop ("continue the current task"); a tool-less side
        // call — a summary, a recap — is a different job and must not be told to carry on.
        let prefill_seed = prefill_seed.filter(|_| !tools.is_empty());
        if let Some(prefill) = partial_prefill(prefill_seed.as_deref(), opts) {
            genai_messages.push(prefill);
        }
        crate::cache_hints::mark_cache_breakpoints(
            model,
            &mut genai_messages,
            crate::cache_hints::stable_prefix_end(messages),
        );
        let mut req = ChatRequest::new(genai_messages);
        if !tools.is_empty() {
            req = req.with_tools(tools.iter().map(to_genai_tool).collect::<Vec<_>>());
        }

        // Capture flags so the terminal End event carries usage + tool calls.
        let mut options = ChatOptions::default()
            .with_capture_usage(true)
            .with_capture_content(true)
            .with_capture_tool_calls(true);
        // A narrow per-call cap (used by tiny auxiliary calls) may tighten but never loosen the
        // provider-wide mesh cap. With neither configured, preserve the provider's native limit.
        let sent_cap =
            crate::effective_output_token_cap(self.max_output_tokens, opts.max_output_tokens)
                .or_else(|| crate::output_cap::learned_output_cap(model));
        let sent_cap = model_quirks::subq_output_floor(model, sent_cap);
        if let Some(cap) = sent_cap {
            options = options.with_max_tokens(cap);
        }
        if opts.require_tool_call && !tools.is_empty() && accepts_required_tool_choice(&model_name)
        {
            options = options.with_tool_choice(genai::chat::ToolChoice::Required);
        }
        // Keep this scoped to the preview model whose endpoint contract we have verified. Other
        // Token Plan models may be non-thinking or expose different optional parameters.
        let qwencloud_thinking = model_name == "qwencloud::qwen3.8-max-preview";
        if qwencloud_thinking {
            options = options.with_extra_body(serde_json::json!({
                "enable_thinking": true,
                "thinking_budget": qwencloud_thinking_budget(opts.effort),
            }));
        }
        // Keep repeated prefixes in the same provider-side cache shard when the endpoint exposes
        // that control. Known server-managed caches (NVIDIA NIM) deliberately omit the field;
        // unknown/custom compatible endpoints stay optimistic and use the narrow fallback below.
        if let Some(cache_key) = opts
            .prompt_cache_key
            .as_deref()
            .filter(|_| crate::prompt_cache::should_send_prompt_cache_key(&model_name))
        {
            options = options.with_prompt_cache_key(cache_key);
        }

        // Keep the reply's own thinking. Some APIs are thinking-mode-only and REQUIRE it echoed
        // back on the next request (DeepSeek rejects the turn otherwise); the End event carries the
        // whole block, which is more reliable than accumulating deltas — a chunk that arrives with
        // answer text alongside it never reaches the reasoning branch of genai's stream reader.
        options = options.with_capture_reasoning_content(true);

        let mut reasoning_engaged = qwencloud_thinking;
        // Apply the caller's reasoning-effort hint when set (e.g. from `/effort high`). Which rung
        // this surface can be asked for — and whether it has a knob at all — is decided by
        // `effort::resolve`, so the generic path, the codex transports and the CLI bridges all
        // clamp against one table instead of three private matches that could drift apart.
        // Resolve against the model's OWN provider ladder. Passing an empty provider fell through
        // to the generic "any reasoning model" ladder (low/medium/high/xhigh), so a provider with
        // its own published rungs was asked for rungs it does not define — Kimi Code was shown as
        // `max` by the mesh while the request on the wire said `xhigh`.
        let effort_decision = forge_types::effort::resolve_id(&model_name, opts.effort);
        if let Some(level) = effort_decision.sent {
            let re = match level {
                EffortLevel::Low => ReasoningEffort::Low,
                EffortLevel::Medium => ReasoningEffort::Medium,
                EffortLevel::High => ReasoningEffort::High,
                EffortLevel::XHigh => ReasoningEffort::XHigh,
                // White-hot's spelling on the wire is `max` (`effort::wire_name`), and genai
                // carries that variant. Collapsing it onto xhigh here meant a surface whose top
                // documented rung IS `max` — Kimi Code publishes exactly low/high/max — could
                // never actually be asked for it: the mesh displayed `max` while the request said
                // `xhigh`. Only a ladder that offers WhiteHot reaches this arm, and on this path
                // that is Kimi Code alone (the CLI bridges do not come through genai).
                EffortLevel::WhiteHot => ReasoningEffort::Max,
            };
            options = options.with_reasoning_effort(re);
            reasoning_engaged = true;
        }

        // Low temperature for deterministic edits/patches — but ONLY for a model that takes one.
        //
        // Two DIFFERENT populations refuse a temperature, and the old single gate conflated them
        // with "has an effort control", which is why no non-OpenAI vendor ever received a rung:
        //
        //  - Absolutely, effort or no effort — OpenAI's reasoning line. OpenCode Go's
        //    Responses-served `gpt-5.6-luna` answers `[invalid_request_error] Unsupported
        //    parameter: 'temperature' is not supported with this model` and the turn dies
        //    (2026-09-02), and OpenAI documents the same restriction for the whole line.
        //  - Only while reasoning is engaged — Anthropic rejects a non-default temperature with
        //    extended thinking on, and qwencloud's endpoint is thinking-only. Both take one
        //    happily with reasoning off.
        //
        // Gemini and the rest now get an effort AND a temperature, which is correct: they accept
        // both, and only the conflated gate ever suggested otherwise.
        let temperature_refused = forge_types::effort::model_rejects_temperature(&model_name)
            || (reasoning_engaged
                && forge_types::effort::thinking_forbids_temperature(&model_name));
        if !temperature_refused {
            if let Some(temp) = opts.temperature {
                options = options.with_temperature(crate::wire_params::temperature_for_wire(temp));
            }
        }

        // Repetition penalties and OpenRouter's data policy (see `wire_params`). Keyed on Forge's
        // id: genai renames `openrouter` to `open_router`, which no provider list matches.
        options = crate::wire_params::with_extra_body_fragments(options, model, opts);

        // Structured-output request (OpenAI `response_format`): map to the provider's JSON-mode /
        // JSON-schema knob so a caller asking for JSON actually gets JSON. Providers that don't
        // support it ignore the field (genai's documented behaviour).
        if let Some(rf) = &opts.response_format {
            let genai_rf = match rf {
                ResponseFormat::JsonObject => ChatResponseFormat::JsonMode,
                ResponseFormat::JsonSchema { name, schema } => {
                    ChatResponseFormat::JsonSpec(JsonSpec::new(name.clone(), schema.clone()))
                }
            };
            options = options.with_response_format(genai_rf);
        }

        let uncached_req = req.clone();
        let gemini_cache_applied = if let Some(cache_key) = opts.prompt_cache_key.as_deref() {
            self.apply_gemini_explicit_cache(&model_name, &mut req, &mut options, cache_key)
                .await
        } else {
            false
        };

        // Stall guards: a hung connection or a stream that goes silent must not freeze the
        // turn forever. A timeout surfaces as `Unavailable` (retryable), so the mesh fails over
        // to the next model instead of spinning indefinitely (docs/features/mesh-routing.md).
        let mut first = tokio::time::timeout(
            CONNECT_TIMEOUT,
            self.client
                .exec_chat_stream(model_name.as_str(), req.clone(), Some(&options)),
        )
        .await
        .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
        .map_err(|e| classify_genai_error(&e));

        // `prompt_cache_key` is implemented by OpenAI and some compatible providers (including
        // Qwen Cloud), while strict compatible gateways reject unknown fields instead of ignoring
        // them. Keep caching opportunistic and compatibility universal: retry once without only
        // that hint when the provider names it as an unsupported request parameter. This occurs
        // before a stream is accepted, so no text/tool event can be duplicated.
        // OpenCode Go serves each model on ONE wire format and `/models` does not say which:
        // a model sent to the wrong one answers an instant, deterministic 5xx/401 (measured
        // 2026-09-02: gpt-5.6-luna 500, grok-4.6 401, grok-4.5 503, muse-spark 500 on
        // chat/completions; all fine on responses). The adapter seeds the known families;
        // anything it does not know yet is learned here from that failure shape, once, and
        // kept only if the Responses path actually answers — a genuine outage on a
        // chat-only model must not flip it onto a path that would then fail forever.
        if let Some(bare) = model
            .strip_prefix("opencode_go::")
            .or_else(|| model.strip_prefix("opencode::"))
        {
            if first.as_ref().is_err_and(opencode_go_wrong_endpoint)
                && !genai::opencode_go::is_responses_model(bare)
            {
                genai::opencode_go::mark_responses_model(bare);
                tracing::info!(
                    model,
                    "opencode_go rejected the chat/completions path; retrying on the Responses API"
                );
                let retry = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    self.client
                        .exec_chat_stream(model_name.as_str(), req.clone(), Some(&options)),
                )
                .await
                .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
                .map_err(|e| classify_genai_error(&e));
                if retry.is_ok() {
                    first = retry;
                } else {
                    genai::opencode_go::unmark_responses_model(bare);
                }
            }
        }

        if options.prompt_cache_key.is_some()
            && first
                .as_ref()
                .is_err_and(crate::prompt_cache_key_unsupported)
        {
            tracing::debug!(
                provider = model.split("::").next().unwrap_or(""),
                "provider rejected prompt_cache_key; retrying with automatic prefix caching"
            );
            options.prompt_cache_key = None;
            first = tokio::time::timeout(
                CONNECT_TIMEOUT,
                self.client
                    .exec_chat_stream(model_name.as_str(), req.clone(), Some(&options)),
            )
            .await
            .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
            .map_err(|e| classify_genai_error(&e));
        }

        // Anthropic-style breakpoints and Bedrock Converse cachePoint blocks are also optional
        // capabilities. Older models/endpoints can reject them. Strip only the per-message cache
        // controls and retry once when the validation response identifies that cache hint; tools,
        // transcript content, sampling, and every other option remain byte-for-byte equivalent.
        if first.as_ref().is_err_and(crate::cache_control_unsupported) {
            tracing::debug!(
                provider = model.split("::").next().unwrap_or(""),
                "provider rejected explicit cache controls; retrying with automatic prefix caching"
            );
            for message in &mut req.messages {
                message.options = None;
            }
            first = tokio::time::timeout(
                CONNECT_TIMEOUT,
                self.client
                    .exec_chat_stream(model_name.as_str(), req.clone(), Some(&options)),
            )
            .await
            .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
            .map_err(|e| classify_genai_error(&e));
        }

        if gemini_cache_applied
            && first
                .as_ref()
                .is_err_and(crate::gemini_cached_content_rejected)
        {
            tracing::debug!(
                model = model,
                "Gemini rejected cachedContent; retrying with the complete uncached request"
            );
            self.gemini_caches.lock().await.clear();
            req = uncached_req.clone();
            if let Some(extra) = options.extra_body.as_mut().and_then(|v| v.as_object_mut()) {
                extra.remove("cachedContent");
            }
            first = tokio::time::timeout(
                CONNECT_TIMEOUT,
                self.client
                    .exec_chat_stream(model_name.as_str(), req.clone(), Some(&options)),
            )
            .await
            .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
            .map_err(|e| classify_genai_error(&e));
        }

        // On 429: if this provider has ≥2 keys, retry once with the next key — the pool's
        // AtomicUsize has already advanced so the service-target resolver picks the other key
        // automatically. Surface the retry's result (success or any error) to the mesh.
        let res = match first {
            Err(ref e) if e.is_rate_limited() => {
                let provider = model.split("::").next().unwrap_or("");
                if self.pool.has_rotation(provider) {
                    // Retry with the next key — the pool's AtomicUsize has already advanced so
                    // the service-target resolver picks the other key automatically.
                    tokio::time::timeout(
                        CONNECT_TIMEOUT,
                        self.client.exec_chat_stream(
                            model_name.as_str(),
                            req.clone(),
                            Some(&options),
                        ),
                    )
                    .await
                    .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
                    .map_err(|e| classify_genai_error(&e))?
                } else if let Err(e) = first {
                    return Err(e);
                } else {
                    unreachable!()
                }
            }
            other => other?,
        };

        let mut stream = res.stream;
        let mut content = String::new();
        let mut dsml_guard = crate::dsml_stream_guard::DsmlStreamGuard::default();
        let mut tool_chunks = crate::genai_tool_chunk_progress::ToolChunkProgress::new();
        let mut reasoning = String::new();
        let mut usage = Usage::default();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut emitted_output = false;
        let mut cache_key_fallback_done = options.prompt_cache_key.is_none();
        let mut cache_control_fallback_done =
            !req.messages.iter().any(|message| message.options.is_some());
        let mut gemini_cache_fallback_done = !gemini_cache_applied;
        // Whether a proper finish/`End` event arrived. A stream that closes gracefully mid-generation
        // yields `next() == None` with NO `End` — partial text, no tool calls, no usage — which is
        // otherwise indistinguishable from a real completion. Track this so a silent truncation can
        // be rejected as retryable instead of returned as a phantom success (see below).
        let mut saw_end = false;

        // An *idle* timeout (per chunk), not a total cap: a long generation keeps emitting and
        // resets the clock; only a genuinely stalled stream trips it.
        // The wait for the FIRST chunk of a multi-million-token prompt is the provider's prefill,
        // not a stall; every later chunk keeps the ordinary idle window.
        let mut chunk_wait = crate::prefill_allowance(model, crate::rough_prompt_tokens(messages))
            .map_or(IDLE_TIMEOUT, |a| a.max(IDLE_TIMEOUT));
        while let Some(event) = tokio::time::timeout(chunk_wait, stream.next())
            .await
            .map_err(|_| stall_error("stream stalled", chunk_wait))?
        {
            chunk_wait = IDLE_TIMEOUT;
            let event = match event {
                Ok(event) => event,
                Err(raw) => {
                    let error = classify_genai_error(&raw);
                    let can_reconnect = !emitted_output
                        && content.is_empty()
                        && tool_calls.is_empty()
                        && usage.input_tokens == 0
                        && usage.output_tokens == 0;
                    if can_reconnect
                        && !cache_key_fallback_done
                        && crate::prompt_cache_key_unsupported(&error)
                    {
                        cache_key_fallback_done = true;
                        options.prompt_cache_key = None;
                        tracing::debug!(
                            provider = model.split("::").next().unwrap_or(""),
                            "stream rejected prompt_cache_key; reconnecting without the optional hint"
                        );
                        stream = tokio::time::timeout(
                            CONNECT_TIMEOUT,
                            self.client.exec_chat_stream(
                                model_name.as_str(),
                                req.clone(),
                                Some(&options),
                            ),
                        )
                        .await
                        .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
                        .map_err(|e| classify_genai_error(&e))?
                        .stream;
                        continue;
                    }
                    if can_reconnect
                        && !cache_control_fallback_done
                        && crate::cache_control_unsupported(&error)
                    {
                        cache_control_fallback_done = true;
                        for message in &mut req.messages {
                            message.options = None;
                        }
                        tracing::debug!(
                            provider = model.split("::").next().unwrap_or(""),
                            "stream rejected explicit cache controls; reconnecting without the optional hints"
                        );
                        stream = tokio::time::timeout(
                            CONNECT_TIMEOUT,
                            self.client.exec_chat_stream(
                                model_name.as_str(),
                                req.clone(),
                                Some(&options),
                            ),
                        )
                        .await
                        .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
                        .map_err(|e| classify_genai_error(&e))?
                        .stream;
                        continue;
                    }
                    if can_reconnect
                        && !gemini_cache_fallback_done
                        && crate::gemini_cached_content_rejected(&error)
                    {
                        gemini_cache_fallback_done = true;
                        self.gemini_caches.lock().await.clear();
                        req = uncached_req.clone();
                        if let Some(extra) =
                            options.extra_body.as_mut().and_then(|v| v.as_object_mut())
                        {
                            extra.remove("cachedContent");
                        }
                        tracing::debug!(
                            model = model,
                            "Gemini stream rejected cachedContent; reconnecting with the complete request"
                        );
                        stream = tokio::time::timeout(
                            CONNECT_TIMEOUT,
                            self.client.exec_chat_stream(
                                model_name.as_str(),
                                req.clone(),
                                Some(&options),
                            ),
                        )
                        .await
                        .map_err(|_| stall_error("no response while connecting", CONNECT_TIMEOUT))?
                        .map_err(|e| classify_genai_error(&e))?
                        .stream;
                        continue;
                    }
                    return Err(error);
                }
            };
            match event {
                ChatStreamEvent::Chunk(chunk) => {
                    emitted_output = true;
                    if chunk.content.is_empty() {
                        // OpenAI-compatible function-argument deltas are represented by genai as
                        // empty text chunks while it accumulates their native payload internally.
                        // Count them as provider progress instead of fake zero-length answer text.
                        on_event(StreamEvent::ProviderActivity);
                    } else {
                        content.push_str(&chunk.content);
                        let shown = dsml_guard.push(&chunk.content);
                        if shown.is_empty() {
                            on_event(StreamEvent::ProviderActivity);
                        } else {
                            on_event(StreamEvent::Text(shown));
                        }
                    }
                }
                ChatStreamEvent::ReasoningChunk(chunk) => {
                    emitted_output = true;
                    // Extended-thinking delta: streamed for display, not part of the answer — and
                    // accumulated, because thinking-mode APIs demand it back on the next request.
                    // The deltas are the reliable source: a reply that ALSO calls a tool ends with
                    // an End event carrying no reasoning at all, which is exactly the reply whose
                    // reasoning DeepSeek insists on seeing again.
                    reasoning.push_str(&chunk.content);
                    on_event(StreamEvent::Reasoning(chunk.content.clone()));
                }
                ChatStreamEvent::End(end) => {
                    saw_end = true;
                    *repeated =
                        crate::wire_params::cut_for_repetition(end.captured_stop_reason.as_ref());
                    // Prefer the End event's copy only when the deltas gave us nothing.
                    if reasoning.is_empty() {
                        if let Some(r) = &end.captured_reasoning_content {
                            reasoning = r.clone();
                        }
                    }
                    let output_limit_reached = end
                        .captured_stop_reason
                        .as_ref()
                        .is_some_and(genai::chat::StopReason::is_max_tokens);
                    if let Some(u) = &end.captured_usage {
                        usage = normalize_usage(u);
                    }
                    let cap_raised = output_limit_reached
                        && crate::output_cap::learn_small_output_default(
                            model,
                            sent_cap,
                            usage.output_tokens,
                        );
                    // Some providers deliver text only at the end (not chunked).
                    if content.is_empty() {
                        if let Some(text) = end.captured_first_text() {
                            content.push_str(text);
                            let shown = dsml_guard.push(text);
                            if !shown.is_empty() {
                                on_event(StreamEvent::Text(shown));
                            }
                        }
                    }
                    if let Some(tcs) = end.captured_into_tool_calls() {
                        tool_calls = tcs
                            .into_iter()
                            .map(|tc| ToolCall {
                                id: tc.call_id,
                                name: tc.fn_name,
                                // genai falls back to the raw accumulated string when its own
                                // end-of-stream parse fails (a dropped/duplicated chunk); repair
                                // it here so a malformed call can never be stored/replayed as-is
                                // (see `repair_malformed_args` doc comment for why that matters).
                                args: crate::output_cap::normalize_tool_arguments(
                                    tc.fn_arguments,
                                    output_limit_reached,
                                    cap_raised,
                                ),
                            })
                            .collect();
                    }
                }
                // genai buffers provider-native tool-call argument deltas until `End`, where the
                // complete JSON is decoded above. They still prove the connection is making
                // progress; forward a content-free heartbeat so forge-core's independent idle
                // watchdog does not mistake a long, healthy tool argument for a dead stream.
                ChatStreamEvent::ToolCallChunk(c) => on_event(tool_chunks.observe(&c.tool_call)),
                // genai yields Start when the stream is first polled, before the server has sent a
                // byte; counting it as activity disarmed the first-event deadline entirely.
                ChatStreamEvent::Start => {}
                _ => on_event(StreamEvent::ProviderActivity),
            }
        }

        let held = dsml_guard.finish();
        if !held.is_empty() {
            on_event(StreamEvent::Text(held));
        }

        // Recovery pass: some native adapters (e.g. genai's Gemini adapter on newer models) don't
        // decode the model's function calls into structured tool_calls — they leak into `content`
        // as `<invoke>`/`<tool_call>` markup. Without this, Forge sees no tool calls, treats the
        // narration as a final answer, and "succeeds" without acting (the phantom-release bug). When
        // the structured capture came back empty, reconstruct calls from the text and strip the
        // markup so the visible content stays clean.
        if tool_calls.is_empty() {
            let (recovered, cleaned) = crate::recover_text_tool_calls(&content);
            if !recovered.is_empty() {
                tool_calls = recovered;
                content = cleaned;
            }
        }

        // Phantom-success guard: if the stream ended WITHOUT any completion signal (no `End`/finish
        // event, no usage) AND produced no tool calls, it was almost certainly truncated mid-flight
        // (e.g. the connection closed cleanly just before a tool call). Returning the partial
        // narration as `Ok` would make the mesh treat it as a final answer and stop acting. Surface
        // a retryable error instead so failover/retry kicks in. A legitimately empty-but-finished
        // response (an `End` event arrived) still succeeds.
        if is_phantom_truncation(saw_end, !tool_calls.is_empty(), &usage) {
            return Err(ProviderError::Unavailable(
                "stream closed without a completion signal (truncated mid-generation)".to_string(),
            ));
        }

        Ok(ModelResponse {
            content,
            tool_calls,
            usage,
            reasoning,
            reasoning_items: Vec::new(),
            quotas: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    /// DeepSeek in thinking mode answers `The reasoning_content in the thinking mode must be
    /// passed back to the API` and rejects the whole request when the assistant's reasoning is
    /// missing. That killed every tool-using turn on `deepseek::*` right after the first tool
    /// result: text-only replies worked because they never make a follow-up request.
    #[test]
    fn an_assistant_tool_call_replays_its_reasoning() {
        let call = forge_types::ToolCall {
            id: "call-1".to_string(),
            name: "shell".to_string(),
            args: serde_json::json!({}),
        };
        // The shape that failed live: a tool call with no prose at all.
        let silent = vec![
            Message::assistant_tool_calls("", vec![call.clone()]).with_reasoning("why I ran it"),
            Message::tool_result("call-1", "output"),
        ];
        let out = to_genai_messages(&silent, false);
        assert!(
            has_reasoning(&out, "why I ran it"),
            "a wordless tool call must still carry its reasoning"
        );

        // With prose, the reasoning rides on the tool-call message and is not duplicated onto the
        // text message — DeepSeek pairs it with the call.
        let spoken = vec![
            Message::assistant_tool_calls("running it", vec![call]).with_reasoning("why I ran it"),
            Message::tool_result("call-1", "output"),
        ];
        let out = to_genai_messages(&spoken, false);
        assert_eq!(reasoning_parts(&out).len(), 1, "exactly one reasoning part");
        assert!(has_reasoning(&out, "why I ran it"));
    }

    /// DeepSeek checks the field on EVERY assistant message, and a reply carrying both prose and
    /// tool calls is split into two of them here. Verified against the live API (2026-09-10):
    /// omitting `reasoning_content` errors, an empty string is accepted. A tool-calling reply
    /// frequently streams no reasoning at all, so the empty echo is what makes those turns work.
    #[test]
    fn an_api_that_demands_the_field_gets_it_on_every_assistant_message() {
        let call = forge_types::ToolCall {
            id: "call-1".to_string(),
            name: "shell".to_string(),
            args: serde_json::json!({}),
        };
        let messages = vec![Message::assistant_tool_calls("running it", vec![call])];

        let echoed = to_genai_messages(&messages, true);
        let assistants = echoed.len();
        assert_eq!(assistants, 2, "prose and calls are separate messages");
        assert_eq!(
            reasoning_parts(&echoed).len(),
            2,
            "both assistant messages carry the field"
        );

        // Providers that never ask for it must not gain empty fields.
        assert!(reasoning_parts(&to_genai_messages(&messages, false)).is_empty());
    }

    #[test]
    fn groq_never_gets_reasoning_content_but_deepseek_does() {
        let call = forge_types::ToolCall {
            id: "call_0".to_string(),
            name: "read_file".to_string(),
            args: serde_json::json!({"path": "/etc/hostname"}),
        };
        let thought =
            Message::assistant_tool_calls("checking", vec![call]).with_reasoning("need the file");
        let msgs = vec![Message::user("go"), thought];

        for echo in [false, true] {
            let groq = genai_messages_for("groq::openai/gpt-oss-120b", &msgs, echo);
            assert!(reasoning_parts(&groq).is_empty(), "echo={echo}");
        }
        let ds = genai_messages_for("deepseek::deepseek-v4-pro", &msgs, false);
        assert_eq!(
            reasoning_parts(&ds),
            vec![String::new(), "need the file".to_string()]
        );
        let other = genai_messages_for("zai::glm-5", &msgs, false);
        assert_eq!(reasoning_parts(&other), vec!["need the file".to_string()]);
    }

    // Captured shape: a DeepSeek reply behind a custom gateway that streamed `reasoning_content`
    // and a tool call. The reasoning rides back verbatim on the tool-call message, and a family
    // profile (`echo_reasoning`) adds the empty field on a reply that streamed none.
    #[test]
    fn gateway_deepseek_reasoning_round_trips_on_the_tool_call_turn() {
        let call = forge_types::ToolCall {
            id: "call_0".to_string(),
            name: "read_file".to_string(),
            args: serde_json::json!({"path": "/etc/hostname"}),
        };
        let mut thought = Message::assistant_tool_calls("", vec![call.clone()]);
        thought.reasoning = Some("Need the hostname; read the file.".to_string());
        let out = to_genai_messages(&[thought], false);
        assert_eq!(
            reasoning_parts(&out),
            vec!["Need the hostname; read the file."]
        );

        let silent = Message::assistant_tool_calls("", vec![call]);
        assert!(
            reasoning_parts(&to_genai_messages(std::slice::from_ref(&silent), false)).is_empty()
        );
        let echoed = to_genai_messages(&[silent], true);
        assert_eq!(reasoning_parts(&echoed), vec![String::new()]);
    }

    #[test]
    fn thinking_only_apis_are_forced_to_echo_their_reasoning() {
        assert!(requires_reasoning_echo("deepseek::deepseek-flash"));
        assert!(requires_reasoning_echo("deepseek::deepseek-v4-pro"));
        assert!(requires_reasoning_echo("kimi::k3"));
        assert!(requires_reasoning_echo("kimi::kimi-for-coding"));
        assert!(!requires_reasoning_echo("openai::gpt-4o-mini"));
        // A thinking model served by another provider does not enforce the echo.
        assert!(!requires_reasoning_echo("nvidia::deepseek-ai/deepseek-r1"));
        assert!(!requires_reasoning_echo("nvidia::moonshotai/kimi-k3"));
    }

    #[test]
    fn a_configured_seed_prefills_and_an_absent_one_does_nothing() {
        let opts = CompletionOptions::default();
        let seed = "I will continue the current task carefully and completely.";
        let prefill = partial_prefill(Some(seed), &opts).expect("a configured seed prefills");
        assert_eq!(prefill.role, ChatRole::Assistant);
        assert_eq!(prefill.partial, Some(true), "flagged partial: true");
        assert!(
            prefill.content.texts().iter().all(|t| t.is_empty()),
            "empty prose"
        );
        assert_eq!(
            prefill.content.joined_reasoning_content().as_deref(),
            Some(seed)
        );

        // Off by default: no configured seed, no prefill. A blank/whitespace entry is also off,
        // so clearing the value in config disables it without deleting the key.
        assert!(partial_prefill(None, &opts).is_none());
        assert!(partial_prefill(Some(""), &opts).is_none());
        assert!(partial_prefill(Some("   "), &opts).is_none());

        // Structured output must not mix with Partial Mode.
        let json = CompletionOptions {
            frequency_penalty: None,
            presence_penalty: None,
            response_format: Some(ResponseFormat::JsonObject),
            ..CompletionOptions::default()
        };
        assert!(partial_prefill(Some(seed), &json).is_none());
    }

    #[test]
    fn a_reply_with_no_reasoning_carries_no_reasoning_part() {
        let out = to_genai_messages(&[Message::assistant("plain answer")], false);
        assert!(
            reasoning_parts(&out).is_empty(),
            "providers that never send reasoning must not gain an empty part"
        );
    }

    fn reasoning_parts(messages: &[ChatMessage]) -> Vec<String> {
        messages
            .iter()
            .flat_map(|m| {
                m.content
                    .parts()
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::ReasoningContent(r) => Some(r.to_string()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn has_reasoning(messages: &[ChatMessage], want: &str) -> bool {
        reasoning_parts(messages).iter().any(|r| r == want)
    }

    /// The temperature gate is the model family, not the effort flag: OpenAI's reasoning line
    /// rejects a custom temperature whether or not an effort hint engaged it this turn. Live
    /// failure this pins: OpenCode Go's Responses-served `gpt-5.6-luna` answered `Unsupported
    /// parameter: 'temperature' is not supported with this model` and the turn died (2026-09-02).
    ///
    /// Asserts `model_rejects_temperature` specifically, NOT "is a reasoning model" — those became
    /// different questions once Claude and Gemini gained rungs, and they take a temperature.
    #[test]
    fn families_that_reject_a_temperature_are_recognised_under_every_namespace() {
        for id in [
            "opencode_go::gpt-5.6-luna",
            "codex-oauth::gpt-5.6-sol",
            "openai::o3-mini",
            "nvidia::deepseek-ai/deepseek-r1",
            // GPT-6. Live failure this pins: `explabs::gpt-6-astra` answered
            // `unsupported_parameter: The parameter 'temperature' is not supported by this model
            // route` and the turn died (2026-09-05) — the gpt-5 needle did not cover it.
            "explabs::gpt-6-astra",
            "opencode::gpt-6-astra",
            "codex-cli::gpt-6-astra",
        ] {
            assert!(
                forge_types::effort::model_rejects_temperature(id),
                "{id} rejects a custom temperature"
            );
        }
        for id in [
            "opencode_go::glm-5.3-flash",
            "groq::llama-3.3-70b-versatile",
        ] {
            assert!(
                !forge_types::effort::model_rejects_temperature(id),
                "{id} takes a temperature"
            );
        }
    }

    use super::*;
    use serde_json::json;

    fn test_azure(endpoint: &str, env_var: &str) -> AzureProvider {
        AzureProvider {
            endpoint: endpoint.to_string(),
            api_version: "2024-10-21".to_string(),
            env_var: env_var.to_string(),
            deployments: vec!["gpt4o".to_string()],
            free: false,
            label: String::new(),
        }
    }

    #[test]
    fn per_call_output_cap_tightens_but_never_loosens_provider_cap() {
        assert_eq!(
            crate::effective_output_token_cap(None, Some(128)),
            Some(128)
        );
        assert_eq!(
            crate::effective_output_token_cap(Some(64), Some(128)),
            Some(64)
        );
        assert_eq!(
            crate::effective_output_token_cap(Some(512), Some(128)),
            Some(128)
        );
        assert_eq!(
            crate::effective_output_token_cap(Some(512), None),
            Some(512)
        );
        assert_eq!(crate::effective_output_token_cap(None, None), None);
        assert_eq!(crate::effective_output_token_cap(None, Some(0)), None);
    }

    /// OpenCode Go reported (2026-09-04) that Forge's traffic arrived as "Unknown client" with no
    /// `x-opencode-session`, and said requests missing the header may error from 09/06. Both are
    /// sent on every provider request now, so this pins the two header names and the shape of the
    /// values — a rename or an accidental drop is a live outage against that deadline.
    #[test]
    fn every_provider_request_identifies_forge_and_its_conversation() {
        let headers = provider_default_headers();

        let ua = headers
            .get(reqwest::header::USER_AGENT)
            .expect("a request with no user agent is what made us 'Unknown client'")
            .to_str()
            .unwrap();
        assert!(ua.starts_with("forge/"), "{ua}");
        assert!(
            !ua.contains(std::env::consts::OS)
                || ua == format!("forge/{}", env!("CARGO_PKG_VERSION")),
            "identify the tool, do not fingerprint the machine: {ua}"
        );

        let session = headers
            .get("x-opencode-session")
            .expect("OpenCode Go requires one stable id per conversation")
            .to_str()
            .unwrap();
        assert!(!session.is_empty());
        assert_eq!(
            session,
            conversation_id(),
            "the header must carry the SAME id the process reports, or it is not stable"
        );
    }

    /// "Stable per conversation" is the whole point: the id must not change under a later caller,
    /// or traffic already in flight gets renumbered mid-conversation.
    #[test]
    fn the_conversation_id_is_first_wins_and_never_empty() {
        let first = conversation_id().to_string();
        set_conversation_id("some-other-session");
        assert_eq!(conversation_id(), first, "a later setter must not renumber");
        set_conversation_id("");
        assert_eq!(conversation_id(), first);
        assert!(!first.is_empty());
    }

    #[test]
    fn azure_service_target_builds_override_url_and_api_key_header() {
        let azure = test_azure("https://res.openai.azure.com", "AZURE_OPENAI_API_KEY");
        let st = azure_service_target(&azure, "gpt4o", "sk-secret");
        match st.auth {
            AuthData::RequestOverride { url, headers } => {
                assert_eq!(
                    url,
                    "https://res.openai.azure.com/openai/deployments/gpt4o/chat/completions?api-version=2024-10-21"
                );
                let api_key = headers.iter().find(|(k, _)| k.as_str() == "api-key");
                assert_eq!(api_key.map(|(_, v)| v.as_str()), Some("sk-secret"));
                // Azure authenticates with `api-key`, never `Authorization: Bearer`.
                assert!(headers.iter().all(|(k, _)| k.as_str() != "Authorization"));
            }
            other => panic!("expected RequestOverride, got {other:?}"),
        }
        // The OpenAI adapter shapes the (standard) request body; deployment is the body model.
        assert_eq!(st.model.model_name.as_str(), "gpt4o");
    }

    #[tokio::test]
    async fn azure_routes_through_genai_to_the_deployment_url_with_api_key() {
        // Mock the HTTP layer — never hit real Azure. Prove an `azure::<deployment>` id is routed by
        // the resolver to Azure's deployment-scoped URL, with the `api-key` header and the
        // `api-version` query, and that the standard OpenAI response body round-trips back.
        let server = httpmock::MockServer::start();
        let env_var = "FORGE_AZURE_TEST_KEY";
        std::env::set_var(env_var, "sk-azure-mock");

        let mock = server.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .path("/openai/deployments/gpt4o/chat/completions")
                .query_param("api-version", "2024-10-21")
                .header("api-key", "sk-azure-mock");
            then.status(200)
                .header("content-type", "application/json")
                .json_body(json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "model": "gpt4o",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "hello from azure"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3}
                }));
        });

        let azure = test_azure(&server.base_url(), env_var);
        let client = build_client_full(std::sync::Arc::new(KeyPool::default()), Some(azure));
        let req = ChatRequest::new(vec![ChatMessage::user("hi")]);
        let res = client
            .exec_chat("azure::gpt4o", req, None)
            .await
            .expect("azure chat completes against the mock");

        std::env::remove_var(env_var);
        mock.assert(); // the deployment URL + api-key header + api-version query were all matched
        assert_eq!(
            res.first_text().map(str::to_string).as_deref(),
            Some("hello from azure")
        );
    }

    #[test]
    fn ollama_v1_endpoint_normalizes_host_forms() {
        assert_eq!(
            ollama_v1_endpoint("http://localhost:11434"),
            "http://localhost:11434/v1/"
        );
        // Bare host (ollama's common OLLAMA_HOST form) gets a scheme.
        assert_eq!(
            ollama_v1_endpoint("127.0.0.1:11434"),
            "http://127.0.0.1:11434/v1/"
        );
        // A trailing slash isn't doubled.
        assert_eq!(
            ollama_v1_endpoint("http://box:11434/"),
            "http://box:11434/v1/"
        );
    }

    #[test]
    fn cache_breakpoints_mark_system_and_last_message() {
        let msgs = [
            Message::system("you are forge"),
            Message::user("hi"),
            Message::assistant("hello"),
            Message::user("fix this bug"),
        ];
        let mut genai = to_genai_messages(&msgs, false);
        crate::cache_hints::mark_cache_breakpoints("anthropic::claude-opus-5", &mut genai, None);
        // System (idx 0) and final user message (idx 3) carry a cache breakpoint; the middle
        // turns don't, so the cache reads the largest stable prefix.
        assert!(genai[0].options.is_some(), "system should be a breakpoint");
        assert!(genai[1].options.is_none());
        assert!(genai[2].options.is_none());
        assert!(
            genai[genai.len() - 1].options.is_some(),
            "last message should be a breakpoint"
        );
    }

    #[test]
    fn cache_breakpoint_anchors_on_the_last_leading_system_message() {
        // Forge stacks several system messages (base prompt + env + AGENTS.md). The breakpoint must
        // sit on the LAST of them so the whole standing prefix is cached, not just the first.
        let msgs = [
            Message::system("base prompt"),
            Message::system("<env>"),
            Message::system("AGENTS.md"),
            Message::user("do it"),
        ];
        let mut genai = to_genai_messages(&msgs, false);
        crate::cache_hints::mark_cache_breakpoints("anthropic::claude-opus-5", &mut genai, None);
        assert!(genai[0].options.is_none(), "not just the first system");
        assert!(genai[1].options.is_none());
        assert!(
            genai[2].options.is_some(),
            "last leading system carries the breakpoint"
        );
        assert!(genai[3].options.is_some(), "final message too");
    }

    #[test]
    fn a_pinned_block_gets_its_own_breakpoint_behind_the_stable_prefix() {
        // The prompt and env block never change; the pinned block behind them moves with the
        // session's instructions and tasks. A breakpoint on each keeps the stable part cached.
        let msgs = [
            Message::system("base prompt"),
            Message::system("<env>"),
            Message::system("[session context]").with_kind(forge_types::MessageKind::Pinned),
            Message::user("do it"),
        ];
        assert_eq!(crate::cache_hints::stable_prefix_end(&msgs), Some(1));
        let mut genai = to_genai_messages(&msgs, false);
        crate::cache_hints::mark_cache_breakpoints(
            "anthropic::claude-opus-5",
            &mut genai,
            crate::cache_hints::stable_prefix_end(&msgs),
        );
        assert!(genai[0].options.is_none());
        assert!(genai[1].options.is_some(), "end of the stable prefix");
        assert!(genai[2].options.is_some(), "end of the pinned block");
        assert!(genai[3].options.is_some(), "final message");

        let without = [Message::system("base prompt"), Message::user("do it")];
        assert_eq!(crate::cache_hints::stable_prefix_end(&without), None);
    }

    #[test]
    fn cache_breakpoints_on_empty_is_noop() {
        let mut empty: Vec<ChatMessage> = Vec::new();
        crate::cache_hints::mark_cache_breakpoints("anthropic::claude-opus-5", &mut empty, None);
        assert!(empty.is_empty());
    }

    #[test]
    fn openai_compatible_cached_tokens_are_preserved_in_forge_usage() {
        let provider_usage = genai::chat::Usage {
            prompt_tokens: Some(12_056),
            prompt_tokens_details: Some(genai::chat::PromptTokensDetails {
                cached_tokens: Some(11_520),
                ..Default::default()
            }),
            completion_tokens: Some(35),
            ..Default::default()
        };

        assert_eq!(
            normalize_usage(&provider_usage),
            Usage {
                input_tokens: 12_056,
                output_tokens: 35,
                cached_input_tokens: Some(11_520),
                cost_usd: 0.0,
                ..Default::default()
            }
        );
    }

    #[test]
    fn cache_write_and_reasoning_counts_reach_forge_usage() {
        let provider_usage = genai::chat::Usage {
            prompt_tokens: Some(10_000),
            prompt_tokens_details: Some(genai::chat::PromptTokensDetails {
                cached_tokens: Some(6_000),
                cache_creation_tokens: Some(1_500),
                ..Default::default()
            }),
            completion_tokens: Some(400),
            completion_tokens_details: Some(genai::chat::CompletionTokensDetails {
                reasoning_tokens: Some(250),
                ..Default::default()
            }),
            ..Default::default()
        };
        let usage = normalize_usage(&provider_usage);
        assert_eq!(usage.cache_write_tokens, Some(1_500));
        assert_eq!(usage.reasoning_tokens, Some(250));
        assert_eq!(usage.cached_input_tokens, Some(6_000));
    }

    /// A gateway's `usage.cost` survives the genai fork's usage parse and lands on Forge's usage as
    /// the provider-reported charge; a malformed one is dropped without losing the token counts.
    #[test]
    fn a_reported_usage_cost_is_carried_and_a_malformed_one_does_not_break_usage() {
        let parse = |v: serde_json::Value| {
            normalize_usage(&serde_json::from_value::<genai::chat::Usage>(v).expect("usage"))
        };
        // InferHub-style usage object.
        let usage = parse(json!({
            "prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17, "cost": 0.000021
        }));
        assert_eq!(usage.input_tokens, 12);
        assert_eq!(usage.reported_cost_usd, Some(0.000021));
        let stringy = parse(json!({"prompt_tokens": 12, "completion_tokens": 5, "cost": "0.5"}));
        assert_eq!(stringy.reported_cost_usd, Some(0.5));
        for bad in [
            json!("n/a"),
            json!(-1.0),
            json!({"total": 1}),
            serde_json::Value::Null,
        ] {
            let usage = parse(json!({"prompt_tokens": 12, "completion_tokens": 5, "cost": bad}));
            assert_eq!(usage.reported_cost_usd, None);
            assert_eq!(
                usage.output_tokens, 5,
                "token counts must survive a bad cost"
            );
        }
        assert_eq!(parse(json!({"prompt_tokens": 1})).reported_cost_usd, None);
    }

    /// Live reproduction (needs an OpenRouter key; run with `--ignored`). Proves both halves of the
    /// context-overflow diagnosis against the SAME model from the failed turn
    /// (`cohere/north-mini-code:free`, which appeared as "unavailable" in the user's log):
    ///   1. an oversized prompt fails as a retryable `Unavailable` (the cascade cause), and
    ///   2. an in-window prompt to that same model succeeds (the model itself is healthy — the
    ///      fix is to trim to the window, not to avoid the model).
    /// `cargo test -p forge-provider -- --ignored openrouter_overflow`.
    #[tokio::test]
    #[ignore = "hits the live OpenRouter API; needs a key"]
    async fn openrouter_overflow_is_retryable_then_in_window_succeeds() {
        forge_config::inject_provider_keys();
        let provider = GenAiProvider::new().with_max_output_tokens(64);
        let model = "openrouter::cohere/north-mini-code:free";
        let mut sink = |_: StreamEvent| {};

        // 1. Overflow: ~1.6M chars ≈ 400k tokens, well over this model's ~256k window.
        let big = [Message::user("word ".repeat(330_000))];
        let err = provider
            .complete(model, &big, &[], &mut sink)
            .await
            .expect_err("an oversized prompt must fail");
        assert!(
            err.is_retryable() && !err.is_permanent(),
            "overflow should fail over (transient), got: {err:?}"
        );

        // 2. In-window: a normal prompt to the SAME model answers fine.
        let ok = [Message::user("Reply with the single word: pong")];
        let resp = provider
            .complete(model, &ok, &[], &mut sink)
            .await
            .expect("an in-window prompt to a healthy free model should succeed");
        assert!(
            !resp.content.trim().is_empty(),
            "expected a non-empty reply, got empty"
        );
    }

    #[test]
    fn only_a_repeat_finish_counts_as_a_repetition_cut() {
        use crate::wire_params::cut_for_repetition;
        use genai::chat::StopReason;
        assert!(cut_for_repetition(Some(&StopReason::from(
            "repeat".to_string()
        ))));
        assert!(!cut_for_repetition(Some(&StopReason::from(
            "stop".to_string()
        ))));
        assert!(!cut_for_repetition(Some(&StopReason::from(
            "length".to_string()
        ))));
        assert!(!cut_for_repetition(None));
    }

    #[test]
    fn subq_is_never_asked_for_a_forced_tool_call_or_repetition_penalties() {
        assert!(!accepts_required_tool_choice("subq::subq-savant-1.4"));
        assert!(!crate::wire_params::accepts_repetition_penalties(
            "subq::subq-savant-1.4"
        ));
    }

    #[test]
    fn subq_output_caps_are_floored_so_reasoning_cannot_eat_the_reply() {
        use model_quirks::{subq_output_floor, SUBQ_MIN_OUTPUT_TOKENS};
        assert_eq!(
            subq_output_floor("subq::subq-savant-1.4", Some(256)),
            Some(SUBQ_MIN_OUTPUT_TOKENS)
        );
        assert_eq!(
            subq_output_floor("subq::subq-savant-1.4", Some(64_000)),
            Some(64_000)
        );
        assert_eq!(subq_output_floor("subq::subq-savant-1.4", None), None);
        assert_eq!(subq_output_floor("kimi::k3", Some(256)), Some(256));
    }

    #[test]
    fn only_verified_providers_are_asked_for_a_required_tool_call() {
        assert!(accepts_required_tool_choice("kimi::k3-256k"));
        assert!(!accepts_required_tool_choice("deepseek::deepseek-v4"));
        assert!(!accepts_required_tool_choice("openai::gpt-4o"));
    }

    #[test]
    fn to_genai_model_passes_namespaced_ids_through() {
        // Native providers: namespace kept verbatim so genai selects the adapter explicitly.
        assert_eq!(to_genai_model("ollama::llama3.2"), "ollama::llama3.2");
        assert_eq!(to_genai_model("openai::gpt-4o"), "openai::gpt-4o");
        assert_eq!(
            to_genai_model("anthropic::claude-opus-4-8"),
            "anthropic::claude-opus-4-8"
        );
        assert_eq!(
            to_genai_model("gemini::gemini-2.5-pro"),
            "gemini::gemini-2.5-pro"
        );
        assert_eq!(to_genai_model("xai::grok-4"), "xai::grok-4");
        assert_eq!(
            to_genai_model("deepseek::deepseek-chat"),
            "deepseek::deepseek-chat"
        );
    }

    #[test]
    fn to_genai_model_renames_openrouter_alias() {
        // Forge says `openrouter`; genai's namespace is `open_router`. The model part —
        // including its `/` and any later separators — is preserved.
        assert_eq!(
            to_genai_model("openrouter::deepseek/deepseek-chat"),
            "open_router::deepseek/deepseek-chat"
        );
        assert_eq!(
            to_genai_model("openrouter::anthropic/claude-sonnet-4-5"),
            "open_router::anthropic/claude-sonnet-4-5"
        );
    }

    #[test]
    fn to_genai_model_passes_free_provider_namespaces_through() {
        // genai 0.6 has native adapters for these — pass the namespaced id straight through.
        for (input, expect) in [
            (
                "groq::llama-3.3-70b-versatile",
                "groq::llama-3.3-70b-versatile",
            ),
            (
                "opencode_go::deepseek-v4-flash",
                "opencode_go::deepseek-v4-flash",
            ),
            (
                "github_copilot::openai/gpt-4.1-mini",
                "github_copilot::openai/gpt-4.1-mini",
            ),
            ("mimo::mimo-v2.5", "mimo::mimo-v2.5"),
            // Cerebras has no native adapter: the id stays namespaced so the client's
            // service-target resolver can detect `cerebras` and retarget the OpenAI endpoint.
            ("cerebras::llama-3.3-70b", "cerebras::llama-3.3-70b"),
        ] {
            assert_eq!(to_genai_model(input), expect);
        }
    }

    #[test]
    fn to_genai_model_splits_on_first_separator() {
        // genai splits namespace on the FIRST `::`, so the remainder stays intact.
        assert_eq!(to_genai_model("openai::a::b"), "openai::a::b");
    }

    #[test]
    fn cerebras_is_not_discoverable_but_adapter_backed_providers_are() {
        // Cerebras is completion-only (custom resolver, no native adapter) → not auto-discoverable,
        // so the discovery loop skips it quietly instead of warning "check your key".
        assert!(!is_discoverable("cerebras"));
        // Providers genai has a native adapter for CAN be listed.
        assert!(is_discoverable("anthropic"));
        assert!(is_discoverable("openai"));
        assert!(is_discoverable("groq"));
        // The OpenRouter alias normalizes to its adapter too.
        assert!(is_discoverable("openrouter"));
    }

    #[test]
    fn key_pool_round_robins_and_skips_single_key_providers() {
        use std::sync::atomic::AtomicUsize;
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            "groq".to_string(),
            (
                vec!["a".to_string(), "b".to_string(), "c".to_string()],
                AtomicUsize::new(0),
            ),
        );
        let pool = KeyPool { providers };
        // Round-robins across the three keys and wraps.
        assert_eq!(pool.next("groq").as_deref(), Some("a"));
        assert_eq!(pool.next("groq").as_deref(), Some("b"));
        assert_eq!(pool.next("groq").as_deref(), Some("c"));
        assert_eq!(pool.next("groq").as_deref(), Some("a"));
        // A provider not in the pool (≤1 key) yields None → genai env default is used unchanged.
        assert_eq!(pool.next("gemini"), None);
    }

    #[test]
    fn to_genai_model_without_prefix_is_verbatim() {
        assert_eq!(to_genai_model("claude-3-5-sonnet"), "claude-3-5-sonnet");
        assert_eq!(to_genai_model(""), "");
    }

    #[test]
    fn qwencloud_reasoning_budget_is_separate_from_output_limit() {
        assert_eq!(qwencloud_thinking_budget(None), 4_096);
        assert_eq!(qwencloud_thinking_budget(Some(EffortLevel::Low)), 1_024);
        assert_eq!(qwencloud_thinking_budget(Some(EffortLevel::High)), 8_192);
        assert_eq!(
            qwencloud_thinking_budget(Some(EffortLevel::WhiteHot)),
            16_384
        );
    }

    #[test]
    fn a_raised_cap_tells_the_model_to_retry_the_same_call() {
        let retry = crate::output_cap::normalize_tool_arguments(
            serde_json::json!("{\"path\": \"a"),
            true,
            true,
        );
        assert!(retry[crate::TRUNCATED_TOOL_ARGS_KEY]
            .as_str()
            .is_some_and(|reason| reason.contains("retry the same call")));
    }

    #[test]
    fn native_output_limit_never_executes_a_salvaged_tool_prefix() {
        let raw =
            serde_json::Value::String(r#"{"content":"<!DOCTYPE html>\n<html lang=\"en\""#.into());
        let repaired = crate::output_cap::normalize_tool_arguments(raw.clone(), false, false);
        assert!(
            repaired.is_object(),
            "ordinary malformed calls use recovery"
        );

        let blocked = crate::output_cap::normalize_tool_arguments(raw, true, false);
        assert!(
            blocked
                .get(crate::TRUNCATED_TOOL_ARGS_KEY)
                .and_then(|value| value.as_str())
                .is_some(),
            "a max-token stop is surfaced as an error instead of a partial write"
        );
    }

    #[test]
    fn maps_all_roles_and_round_trips_tool_call_ids() {
        let msgs = vec![
            Message::system("sys"),
            Message::user("hi"),
            Message::assistant_tool_calls(
                "thinking",
                vec![ToolCall {
                    id: "call_1".into(),
                    name: "read_file".into(),
                    args: json!({"path": "x"}),
                }],
            ),
            Message::tool_result("call_1", "file contents"),
        ];
        let out = to_genai_messages(&msgs, false);
        // system, user, assistant-text, assistant-tool-call, tool-response = 5
        assert_eq!(out.len(), 5, "every role maps to a genai message");
    }

    #[test]
    fn only_the_latest_image_turn_keeps_its_images() {
        use forge_types::ImageAttachment;
        use genai::chat::BinarySource;

        let img = |b: &str| ImageAttachment {
            media_type: "image/png".into(),
            data_base64: b.into(),
        };
        let msgs = vec![
            Message::user_with_images("first", vec![img("aaa")]),
            Message::assistant("ok"),
            Message::user_with_images("second", vec![img("bbb")]),
        ];
        let out = to_genai_messages(&msgs, false);
        let all_binaries: Vec<_> = out.iter().flat_map(|m| m.content.binaries()).collect();
        assert_eq!(
            all_binaries.len(),
            1,
            "only the most recent image-bearing turn should carry images into the request"
        );
        match &all_binaries[0].source {
            BinarySource::Base64(s) => assert_eq!(s.as_ref(), "bbb"),
            other => panic!("expected base64 source, got {other:?}"),
        }
        // The older turn's text must still be present, just without its image.
        assert_eq!(out[0].content.first_text(), Some("first"));
    }

    #[test]
    fn empty_assistant_content_emits_no_stray_text_message() {
        // assistant with empty content but a tool call -> only the tool-call message.
        let msgs = vec![Message::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "c".into(),
                name: "t".into(),
                args: json!({}),
            }],
        )];
        let out = to_genai_messages(&msgs, false);
        assert_eq!(out.len(), 1, "no empty assistant text message");
    }

    // --- Error classification + retry-after parsing (docs/features/mesh-routing.md) ---

    // The exact 429 body from the bug report (truncated to the parts that matter).
    const GEMINI_429: &str = r#"{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details. Quota exceeded for metric: ... limit: 0, model: antigravity. Please retry in 37.047405996s.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"37s"}]}}"#;

    #[test]
    fn exhausted_quota_429_drops_the_useless_short_delay() {
        // GEMINI_429 is `limit: 0` (free tier disabled) — its 37s retryDelay would just thrash,
        // so retry_after is dropped and the caller's longer default bench applies.
        let e = classify_text(GEMINI_429, "stream err".into());
        match e {
            ProviderError::RateLimited { retry_after, .. } => assert_eq!(retry_after, None),
            other => panic!("expected RateLimited, got {other:?}"),
        }
        assert!(e.is_retryable());
    }

    #[test]
    fn resolver_error_no_key_classes_as_permanent_auth() {
        // genai's no-credentials failure ("Resolver error for model 'groq::…'") must be PERMANENT
        // (Auth → excluded), not transient — otherwise the last-resort path re-benches the keyless
        // model forever (the "groq for everything" report).
        let msg = "Resolver error for model 'groq::llama-3.3-70b-versatile (adapter: Groq)'";
        let e = classify_text(msg, msg.into());
        assert!(matches!(e, ProviderError::Auth(_)), "got {e:?}");
        assert!(e.is_permanent());
        assert!(is_auth_config_failure(msg));
        assert!(!is_auth_config_failure(
            "provider unavailable: 502 bad gateway"
        ));
    }

    #[test]
    fn transient_per_minute_429_keeps_its_server_delay() {
        // A genuine per-minute limit (no limit:0 / per-day) honors the short retryDelay.
        let body = r#"{"error":{"code":429,"message":"rate limit, retry soon","status":"RESOURCE_EXHAUSTED","details":[{"@type":"...RetryInfo","retryDelay":"12s"}]}}"#;
        match classify_text(body, "stream err".into()) {
            ProviderError::RateLimited { retry_after, .. } => {
                assert_eq!(retry_after, Some(std::time::Duration::from_secs(12)));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn parse_retry_after_does_not_panic_on_malformed_values() {
        // The bug: an unbounded digit run fed straight to `Duration::from_secs_f64`, which PANICS
        // on a too-large / non-finite value. These adversarial 429 bodies must yield None (or a
        // clamped, sane Duration), never crash the failover path.
        for body in [
            r#""retryDelay": "99999999999999999999s""#, // absurdly large → clamped/None, no panic
            r#""retryDelay": "NaN""#,
            r#""retryDelay": "-5""#,
            r#""retryDelay": "inf""#,
            r#""retryDelay": "1e400s""#,
        ] {
            let d = parse_retry_after_body(body);
            // Whatever it returns, it must be a finite, day-bounded Duration (or None) — never panic.
            if let Some(d) = d {
                assert!(
                    d <= std::time::Duration::from_secs(86_400),
                    "retry-after must be clamped, got {d:?} for {body:?}"
                );
            }
        }
        // A huge value is dropped or clamped, not honored as-is.
        assert!(
            parse_retry_after_body(r#""retryDelay": "99999999999999999999s""#)
                .map(|d| d <= std::time::Duration::from_secs(86_400))
                .unwrap_or(true)
        );
        // duration_from_secs rejects the non-finite / negative cases outright.
        assert_eq!(duration_from_secs(f64::NAN), None);
        assert_eq!(duration_from_secs(f64::INFINITY), None);
        assert_eq!(duration_from_secs(-1.0), None);
        assert_eq!(
            duration_from_secs(1e30),
            Some(std::time::Duration::from_secs(86_400)),
            "absurdly large values clamp to the day cap"
        );
    }

    #[test]
    fn phantom_truncation_rejects_silent_close_keeps_real_completions() {
        let zero = Usage::default();
        // No End, no tool calls, no usage → silent truncation, reject (retryable).
        assert!(is_phantom_truncation(false, false, &zero));
        // A finish/End event arrived → legit, even with an empty/zero-usage answer.
        assert!(!is_phantom_truncation(true, false, &zero));
        // Tool calls present (e.g. recovered from text) → legit even without an End event.
        assert!(!is_phantom_truncation(false, true, &zero));
        // Non-zero usage is itself a completion signal → legit.
        let used = Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Usage::default()
        };
        assert!(!is_phantom_truncation(false, false, &used));
    }

    #[test]
    fn parse_retry_after_reads_retrydelay_and_retry_in() {
        assert_eq!(
            parse_retry_after_body(r#""retryDelay": "37s""#),
            Some(std::time::Duration::from_secs(37))
        );
        let d = parse_retry_after_body("Please retry in 37.047405996s.").unwrap();
        assert!((d.as_secs_f64() - 37.047405996).abs() < 1e-6, "{d:?}");
        assert_eq!(parse_retry_after_body("no cooldown here"), None);
    }

    #[test]
    fn short_keeps_first_line_and_drops_the_json_body() {
        // The real failure: the whole HTTP body was flooding the UI. `short` must cut it.
        let s = classify_text(
            GEMINI_429,
            format!("Web stream error for model 'gemini'.\nBody: {GEMINI_429}"),
        );
        let msg = s.to_string();
        assert!(!msg.contains('{'), "no JSON body in the message: {msg}");
        assert!(
            msg.chars().count() < 200,
            "message is short: {} chars",
            msg.chars().count()
        );
    }

    #[test]
    fn http_413_fails_over_like_a_rate_limit() {
        let body = r#"{"error":{"message":"Request too large for model","type":"tokens","code":"rate_limit_exceeded"}}"#;
        let status = classify_status(413, "HTTP error".into(), body, None);
        assert!(
            matches!(status, ProviderError::RateLimited { .. }),
            "{status:?}"
        );
    }

    #[test]
    fn a_bedrock_inference_profile_blip_is_retried_not_fatal() {
        let body = r#"{"message":"Inference Profile ARN not found"}"#;
        let status = classify_status(404, "HTTP error".into(), body, None);
        assert!(
            matches!(status, ProviderError::Unavailable(_)),
            "{status:?}"
        );
        assert!(status.is_retryable());
        let streamed = classify_text(
            "ResourceNotFoundException: Inference Profile ARN not found",
            "Inference Profile ARN not found".into(),
        );
        assert!(streamed.is_retryable(), "{streamed:?}");
    }

    #[test]
    fn stall_error_is_retryable_unavailable() {
        let e = stall_error("stream stalled", std::time::Duration::from_secs(90));
        assert!(matches!(e, ProviderError::Unavailable(_)));
        assert!(e.is_retryable(), "a stall must fail over");
        assert!(e.to_string().contains("90s"));
    }

    // Regression: a hardcoded 90s inner idle timeout used to sit BELOW the configurable outer
    // governor (`config.mesh.stream_idle_timeout_secs`, tool-doubled), so it pre-empted it and
    // killed long reasoning bursts the outer would have kept. The inner backstop must stay above the
    // outer's largest effective value or the config knob is dead again.
    #[test]
    fn inner_idle_backstop_never_preempts_the_configurable_outer_governor() {
        let outer_default = forge_config::Config::default()
            .mesh
            .stream_idle_timeout_secs;
        let outer_max_effective = outer_default * 2; // stream_with_idle_timeout doubles while a tool runs
        assert!(
            IDLE_TIMEOUT.as_secs() > outer_max_effective,
            "inner backstop {}s must exceed the outer governor's max {}s",
            IDLE_TIMEOUT.as_secs(),
            outer_max_effective,
        );
        assert!(
            crate::oauth_responses::IDLE_TIMEOUT.as_secs() > outer_max_effective,
            "the /responses backstop must also exceed the outer governor's max",
        );
    }

    #[test]
    fn classify_status_maps_codes() {
        let none = None;
        assert!(matches!(
            classify_status(429, "x".into(), "", none),
            ProviderError::RateLimited { .. }
        ));
        assert!(matches!(
            classify_status(401, "x".into(), "", None),
            ProviderError::Auth(_)
        ));
        assert!(matches!(
            classify_status(502, "x".into(), "", None),
            ProviderError::Unavailable(_)
        ));
        assert!(matches!(
            classify_status(503, "x".into(), "", None),
            ProviderError::Overloaded { .. }
        ));
        // 400 misuse is non-retryable — must not fail over.
        let bad = classify_status(400, "x".into(), "", None);
        assert!(matches!(bad, ProviderError::Request(_)));
        assert!(!bad.is_retryable());
    }

    #[test]
    fn nvidia_missing_function_is_a_model_capability_failure() {
        let body = r#"{"status":404,"title":"Not Found","detail":"Function '23d4f03a-b8a6-4adb-a183-7daa083a09cc': Not found for account 'acct'"}"#;
        let error = classify_status(404, "HTTP error".into(), body, None);

        assert!(matches!(error, ProviderError::Capability(_)));
        assert!(error.is_permanent());
        assert!(error.is_retryable(), "the mesh must try another model");
        assert!(
            error.to_string().contains("Function '23d4f03a"),
            "the provider's detail should survive instead of collapsing to HTTP error: {error}"
        );
    }

    #[test]
    fn prompt_cache_key_is_capability_gated_for_nvidia_nim() {
        assert!(!crate::prompt_cache::should_send_prompt_cache_key(
            "nvidia::z-ai/glm-5.2"
        ));
        assert!(crate::prompt_cache::should_send_prompt_cache_key(
            "qwencloud::qwen3.8-max-preview"
        ));
        assert!(crate::prompt_cache::should_send_prompt_cache_key(
            "openai::gpt-5.4"
        ));
        assert!(crate::prompt_cache::should_send_prompt_cache_key(
            "custom::strict-gateway"
        ));
    }

    #[test]
    fn capability_failures_are_permanent_and_fail_over() {
        // 402 (can't afford) → permanent exclusion, but still fails over to another model.
        let credit = classify_status(402, "x".into(), "requires more credits", None);
        assert!(matches!(credit, ProviderError::Capability(_)));
        assert!(credit.is_permanent());
        assert!(
            credit.is_retryable(),
            "must still fail over to another model"
        );

        // 400 body that names a tool-support problem → Capability, not a plain Request.
        let no_tools = classify_status(
            400,
            "x".into(),
            "`tool calling` is not supported with this model",
            None,
        );
        assert!(matches!(no_tools, ProviderError::Capability(_)));
        assert!(no_tools.is_permanent());

        // Streaming path: the same markers in free text.
        for body in [
            "No endpoints found that support tool use",
            "function name or parameters is empty (2013)",
            "model does not support feature: function-calling",
        ] {
            let e = classify_text(body, body.to_string());
            assert!(
                matches!(e, ProviderError::Capability(_)),
                "expected Capability for {body:?}, got {e:?}"
            );
            assert!(e.is_permanent());
        }

        // Gemini 3 rejecting a transcript whose tool calls came from another model family:
        // permanent for this model, but the turn must fail over instead of dying.
        let sig = classify_status(
            400,
            "HTTP error".into(),
            r#"{"error":{"code":400,"message":"Function call is missing a thought_signature in functionCall parts. This is required for tools to work correctly."}}"#,
            None,
        );
        assert!(matches!(sig, ProviderError::Capability(_)), "got {sig:?}");
        assert!(sig.is_retryable() && sig.is_permanent());
        for body in [
            "unsupported content part in message",
            "assistant message is missing signature",
        ] {
            let e = classify_status(400, "x".into(), body, None);
            assert!(
                matches!(e, ProviderError::Capability(_)),
                "expected Capability for {body:?}, got {e:?}"
            );
            let e = classify_text(body, body.to_string());
            assert!(matches!(e, ProviderError::Capability(_)), "got {e:?}");
        }
        // An ordinary malformed request is still a turn-ending Request.
        let plain = classify_status(400, "x".into(), "invalid json payload", None);
        assert!(matches!(plain, ProviderError::Request(_)));

        // A genuine dropped stream is still transient (not permanent).
        let dropped = classify_text("connection reset by peer", "stream dropped".into());
        assert!(matches!(dropped, ProviderError::Unavailable(_)));
        assert!(!dropped.is_permanent());
    }

    #[test]
    fn capability_failure_requires_tool_and_unsupported_to_be_near() {
        // Near each other (same clause) → genuine capability failure.
        assert!(is_capability_failure(
            "`tool calling` is not supported with this model"
        ));
        assert!(is_capability_failure(
            "this model does not support tool use"
        ));
        assert!(is_capability_failure("unsupported: function calling"));
        assert!(is_capability_failure(
            "registry.ollama.ai/library/gemma3 does not support tools"
        ));
        assert!(is_capability_failure(
            "\"auto\" tool choice requires --enable-auto-tool-choice and --tool-call-parser to be set"
        ));

        // Single-turn-only preview models (Gemini/Antigravity) reject multi-turn agentic chat —
        // a permanent per-model incapability, must be excluded not turn-failed.
        assert!(is_capability_failure(
            "Multiturn chat is not enabled for models/antigravity-preview-05-2026"
        ));

        // Both terms present but FAR apart in unrelated clauses → NOT a capability failure (the old
        // anywhere-match bug would have wrongly excluded the model for a week).
        assert!(!is_capability_failure(
            "Tool use works fine on this model. However, JSON / structured-output response_format \
             mode is not supported for the requested configuration."
        ));
        // "unsupported" about something unrelated, with tools merely mentioned far earlier.
        assert!(!is_capability_failure(
            "Your tool calls executed successfully and were applied to the working tree without \
             any error at all. As a separate and entirely unrelated note, the deprecated \
             temperature override flag is unsupported."
        ));
    }

    #[test]
    fn alibaba_throughput_throttle_is_rate_limited_not_permanent() {
        // Live failure: a pinned qwencloud turn died with "model unsupported: Allocated quota
        // exceeded" while the account's subscription quota was 96% unused, and both models worked
        // minutes later. Alibaba answers a per-minute throughput throttle with 429
        // `Throttling.AllocationQuota`, whose OpenAI-compatible body carries `insufficient_quota` —
        // a permanent marker. Excluding the model for days over that is wrong, and a pinned turn
        // gets no backoff because that path only runs for RateLimited.
        let body = r#"{"error":{"code":"Throttling.AllocationQuota","message":"Allocated quota exceeded, please try again later.","type":"insufficient_quota"}}"#;
        assert!(!is_capability_failure(body));

        let classified = classify_status(429, "HTTP error".into(), body, None);
        assert!(
            matches!(classified, ProviderError::RateLimited { .. }),
            "expected RateLimited, got {classified:?}"
        );
        assert!(!classified.is_permanent());

        // The streaming path has no numeric status — the string code must still classify.
        let streamed = classify_error_body(&serde_json::from_str(body).unwrap());
        assert!(
            matches!(streamed, Some(ProviderError::RateLimited { .. })),
            "expected RateLimited from the body classifier, got {streamed:?}"
        );
    }

    #[test]
    fn genuine_insufficient_quota_stays_permanent() {
        // The transient-throttle guard must not blanket-rescue every `insufficient_quota`: an
        // account that is actually out of credit is still a permanent Capability failure.
        let body = r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota, please check your plan and billing details."}}"#;
        assert!(is_capability_failure(body));
        assert!(classify_status(429, "HTTP error".into(), body, None).is_permanent());
    }

    #[test]
    fn cooldown_prefers_server_value_then_default() {
        let rl = ProviderError::RateLimited {
            message: "x".into(),
            retry_after: Some(std::time::Duration::from_secs(37)),
        };
        assert_eq!(
            rl.cooldown(std::time::Duration::from_secs(300)),
            std::time::Duration::from_secs(37)
        );
        let un = ProviderError::Unavailable("x".into());
        assert_eq!(
            un.cooldown(std::time::Duration::from_secs(300)),
            std::time::Duration::from_secs(300)
        );
    }

    #[test]
    fn tool_spec_maps_name_description_and_schema() {
        let schema = json!({"type":"object","properties":{"path":{"type":"string"}}});
        let spec = ToolSpec {
            name: "read_file".into(),
            description: "read a file".into(),
            schema: schema.clone(),
        };
        let tool = to_genai_tool(&spec);
        assert_eq!(tool.name.as_str(), "read_file");
        assert_eq!(tool.description.as_deref(), Some("read a file"));
        assert_eq!(tool.schema.as_ref(), Some(&schema));
    }

    // --- Enterprise / custom-endpoint plumbing ---

    #[test]
    fn bedrock_namespace_maps_to_genai_bedrock_api_and_vertex_passes_through() {
        // `bedrock::…` must resolve to genai's Bearer-token Bedrock adapter (`bedrock_api`); Vertex
        // keeps its namespace as-is.
        assert_eq!(
            to_genai_model("bedrock::anthropic.claude-sonnet-4-5-v1:0"),
            "bedrock_api::anthropic.claude-sonnet-4-5-v1:0"
        );
        assert_eq!(
            to_genai_model("vertex::gemini-2.5-pro"),
            "vertex::gemini-2.5-pro"
        );
        // And the genai adapter actually exists for the mapped name.
        assert!(AdapterKind::from_lower_str("bedrock_api").is_some());
        assert!(AdapterKind::from_lower_str("vertex").is_some());
    }

    #[test]
    fn enterprise_gateways_are_not_listable_but_still_adapter_backed() {
        // Bedrock/Vertex route via genai but have no enumerable models endpoint for our flow → they
        // are skipped quietly in discovery (users pin ids), not warned about as a key failure.
        assert!(!is_discoverable("bedrock"));
        assert!(!is_discoverable("vertex"));
        // Regular providers stay discoverable.
        assert!(is_discoverable("openai"));
        assert!(is_discoverable("groq"));
    }

    #[tokio::test(start_paused = true)]
    async fn discovery_timeout_elapses_to_retryable_unavailable() {
        // A discovery call that never returns must not hang the caller — `with_discovery_timeout`
        // bounds it and surfaces a retryable Unavailable. `start_paused` auto-advances virtual time
        // to the next timer once the task is idle, so this is deterministic and instant.
        let hung = async {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            Ok::<(), ProviderError>(())
        };
        let e = with_discovery_timeout("model listing", hung)
            .await
            .expect_err("a hung discovery call must time out");
        assert!(matches!(e, ProviderError::Unavailable(_)));
        assert!(e.is_retryable(), "a discovery timeout should be retryable");
        assert!(e.to_string().contains("timed out"));
    }

    #[tokio::test(start_paused = true)]
    async fn discovery_timeout_passes_through_a_fast_result() {
        let ok = async { Ok::<u8, ProviderError>(7) };
        assert_eq!(with_discovery_timeout("x", ok).await.unwrap(), 7);
    }

    #[tokio::test]
    async fn qwencloud_style_discovery_authenticates_and_namespaces_chat_models() {
        let server = httpmock::MockServer::start();
        let listing = server.mock(|when, then| {
            when.method(httpmock::Method::GET)
                .path("/compatible-mode/v1/models")
                .header("authorization", "Bearer redacted-test-key");
            then.status(200).json_body(json!({
                "data": [
                    {"id": "qwen3.8-max-preview"},
                    {"id": "deepseek-v4-pro"},
                    {"id": "wan2.7-image-pro"}
                ]
            }));
        });

        let endpoint = format!("{}/compatible-mode/v1/", server.base_url());
        let models = list_custom_models_at("qwencloud", &endpoint, "redacted-test-key")
            .await
            .expect("authenticated OpenAI-compatible discovery should succeed");

        listing.assert();
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            [
                "qwencloud::qwen3.8-max-preview",
                "qwencloud::deepseek-v4-pro"
            ]
        );
    }

    #[tokio::test]
    async fn custom_discovery_captures_display_names_when_published() {
        let server = httpmock::MockServer::start();
        server.mock(|when, then| {
            when.method(httpmock::Method::GET).path("/coding/v1/models");
            then.status(200).json_body(json!({
                "data": [
                    {"id": "k3", "display_name": "K3"},
                    {"id": "kimi-for-coding", "display_name": "K2.8 Preview"},
                    {"id": "bare", "display_name": ""},
                    {"id": "plain"}
                ]
            }));
        });
        let endpoint = format!("{}/coding/v1/", server.base_url());
        let models = list_custom_models_at("kimi", &endpoint, "k")
            .await
            .expect("discovery should succeed");
        assert_eq!(
            models
                .iter()
                .map(|m| (m.id.as_str(), m.display.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("kimi::k3", Some("K3")),
                ("kimi::kimi-for-coding", Some("K2.8 Preview")),
                ("kimi::bare", None),
                ("kimi::plain", None),
            ]
        );
    }

    /// InferHub publishes per-model effort names and output modality; both must survive discovery.
    /// Shapes verbatim from its `/models` (2026-10-14).
    #[tokio::test]
    async fn custom_discovery_keeps_reasoning_levels_and_drops_image_only_models() {
        let server = httpmock::MockServer::start();
        server.mock(|when, then| {
            when.method(httpmock::Method::GET).path("/v1/models");
            then.status(200).json_body(json!({
                "data": [
                    {"id": "cb/glm-5.3", "reasoning_levels": ["low", "high"], "modality": "text"},
                    {"id": "cb/gemini-3.1-flash-image", "modality": "text,image",
                     "output_modality": "image"},
                    {"id": "deepseek-v4-flash"}
                ]
            }));
        });
        let endpoint = format!("{}/v1/", server.base_url());
        let models = list_custom_models_at("inferhub", &endpoint, "k")
            .await
            .expect("discovery should succeed");
        assert_eq!(
            models,
            vec![
                CustomModel {
                    id: "inferhub::cb/glm-5.3".into(),
                    display: None,
                    reasoning_levels: vec!["low".into(), "high".into()],
                },
                CustomModel {
                    id: "inferhub::deepseek-v4-flash".into(),
                    display: None,
                    reasoning_levels: Vec::new(),
                },
            ]
        );
    }

    // --- Per-provider error-classification contract tests ---
    //
    // Feed representative REAL error-body shapes (the typed JSON each vendor returns) through the
    // structured classifier and the text/status fallbacks, asserting the category. A future provider
    // rephrasing its prose is caught here because the typed field still carries the signal.

    #[test]
    fn contract_openai_429_402_401_via_structured_body() {
        // OpenAI rate limit (string code + type).
        let rl = json!({"error":{"message":"Rate limit reached for gpt-4o","type":"requests","code":"rate_limit_exceeded"}});
        assert!(matches!(
            classify_error_body(&rl),
            Some(ProviderError::RateLimited { .. })
        ));
        // OpenAI out-of-quota (billing) → permanent Capability.
        let quota = json!({"error":{"message":"You exceeded your current quota","type":"insufficient_quota","code":"insufficient_quota"}});
        let q = classify_error_body(&quota).expect("classified");
        assert!(matches!(q, ProviderError::Capability(_)));
        assert!(q.is_permanent());
        // OpenAI bad key.
        let auth = json!({"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}});
        assert!(matches!(
            classify_error_body(&auth),
            Some(ProviderError::Auth(_))
        ));
    }

    #[test]
    fn contract_anthropic_overloaded_ratelimit_auth() {
        for (body, want_rl) in [
            (
                json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
                true,
            ),
            (
                json!({"type":"error","error":{"type":"rate_limit_error","message":"rate limited"}}),
                true,
            ),
        ] {
            let e = classify_error_body(&body).expect("classified");
            assert_eq!(
                matches!(e, ProviderError::RateLimited { .. }),
                want_rl,
                "{body}"
            );
        }
        let auth = json!({"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}});
        assert!(matches!(
            classify_error_body(&auth),
            Some(ProviderError::Auth(_))
        ));
    }

    #[test]
    fn contract_gemini_resource_exhausted_and_unauthenticated() {
        let rl = json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Quota exceeded. Please retry in 12s."}});
        match classify_error_body(&rl).expect("classified") {
            // code 429 path → RateLimited (the 12s server hint survives, not a limit:0 quota).
            ProviderError::RateLimited { retry_after, .. } => {
                assert_eq!(retry_after, Some(std::time::Duration::from_secs(12)))
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
        // No numeric code, only the RPC status enum.
        let auth = json!({"error":{"status":"UNAUTHENTICATED","message":"API key not valid"}});
        assert!(matches!(
            classify_error_body(&auth),
            Some(ProviderError::Auth(_))
        ));
    }

    #[test]
    fn contract_groq_429_and_capability_via_status_and_text() {
        // Groq returns an OpenAI-shaped 429 body.
        let rl = json!({"error":{"message":"Rate limit reached","type":"rate_limit_exceeded","code":"rate_limit_exceeded"}});
        assert!(matches!(
            classify_error_body(&rl),
            Some(ProviderError::RateLimited { .. })
        ));
        // Groq llama refusing tool use, leaked on the stream path as free text → Capability.
        let cap = classify_text(
            "tool use is not supported with this model",
            "stream err".into(),
        );
        assert!(matches!(cap, ProviderError::Capability(_)));
        assert!(cap.is_permanent());
    }

    /// The live defect, verbatim. `curl` against groq on 2026-08-30 returned exactly this status
    /// and body for `llama-3.3-70b-versatile`. Before the fix it fell through `classify_status`'s
    /// `match code` catch-all to `ProviderError::Request` — non-retryable AND never benched — so
    /// no `model_health` row was ever written and the mesh kept routing to a dead model.
    #[test]
    fn contract_groq_model_not_found_is_a_permanent_no_access_failure() {
        let body = r#"{"error":{"message":"The model `llama-3.3-70b-versatile` does not exist or you do not have access to it.","type":"invalid_request_error","code":"model_not_found"}}"#;
        let e = classify_status(404, "HTTP error".into(), body, None);

        assert!(matches!(e, ProviderError::NoModelAccess(_)), "got {e:?}");
        assert!(e.is_permanent(), "must be excluded, not benched briefly");
        assert!(e.is_retryable(), "the mesh must fail over to another model");
        assert!(
            !e.is_auth(),
            "the credential is fine — excluding the whole provider would take groq's \
             working models down with it"
        );
        assert!(
            !e.is_credential_failure(),
            "an explicit pin still surfaces this: it is about the model, not the account"
        );
        assert!(
            e.to_string().contains("llama-3.3-70b-versatile"),
            "the provider's message must survive: {e}"
        );
        assert_eq!(e.reason(), "not available on this account");

        // Same body on the structured stream-error path: groq's `code` is the STRING
        // `model_not_found`, which no numeric/rate-limit/auth branch reads, so it used to fall
        // through to text scanning and come back `Unavailable` (a short transient bench).
        let structured = classify_error_body(&serde_json::from_str(body).unwrap());
        assert!(
            matches!(structured, Some(ProviderError::NoModelAccess(_))),
            "got {structured:?}"
        );

        // And on the free-text streaming path.
        let streamed = classify_text(
            "The model `llama-3.3-70b-versatile` does not exist or you do not have access to it.",
            "stream err".into(),
        );
        assert!(
            matches!(streamed, ProviderError::NoModelAccess(_)),
            "got {streamed:?}"
        );
    }

    /// "This account cannot call this model" and "this model is rate-limited right now" must not
    /// collapse into each other: different variant, different message, and a different bench
    /// duration (a permanent exclusion versus the server's own short cooldown).
    #[test]
    fn no_access_and_rate_limit_stay_distinct() {
        let default = std::time::Duration::from_secs(120);
        let no_access = classify_status(
            404,
            "x".into(),
            r#"{"error":{"code":"model_not_found","message":"no such model"}}"#,
            None,
        );
        let limited = classify_status(
            429,
            "x".into(),
            r#"{"error":{"message":"Rate limit reached"}}"#,
            Some(std::time::Duration::from_secs(7)),
        );

        assert!(no_access.is_permanent());
        assert!(!limited.is_permanent(), "a rate limit clears on its own");
        assert_eq!(limited.cooldown(default), std::time::Duration::from_secs(7));
        assert_ne!(no_access.reason(), limited.reason());
        assert!(no_access.to_string().starts_with("model not available"));
        assert!(limited.to_string().starts_with("rate limited"));
    }

    /// The marker set names a MODEL, so an unrelated 404 (a mistyped base URL, a missing route)
    /// keeps its old non-benching `Request` classification rather than excluding a healthy model.
    #[test]
    fn unrelated_404s_are_not_read_as_a_dead_model() {
        for body in [
            r#"{"detail":"Not Found"}"#,
            "404 page not found",
            r#"{"error":{"message":"Unknown request URL. Please check the URL for typos."}}"#,
        ] {
            let e = classify_status(404, "HTTP error".into(), body, None);
            assert!(
                matches!(e, ProviderError::Request(_)),
                "expected Request for {body:?}, got {e:?}"
            );
        }
    }

    #[test]
    fn contract_openrouter_402_and_no_tool_endpoints() {
        // 402 numeric code in the structured body → permanent Capability.
        let pay = json!({"error":{"code":402,"message":"This request requires more credits, or fewer max_tokens."}});
        let e = classify_error_body(&pay).expect("classified");
        assert!(matches!(e, ProviderError::Capability(_)));
        assert!(e.is_permanent());
        // The classic "no endpoints found that support tool use".
        let cap =
            json!({"error":{"message":"No endpoints found that support tool use.","code":404}});
        assert!(matches!(
            classify_error_body(&cap),
            Some(ProviderError::Capability(_))
        ));
    }

    #[test]
    fn contract_sambanova_payment_required_on_stream_path() {
        // SambaNova surfaces 402 as free text on the streaming path → Capability, not a transient.
        let e = classify_text(
            "A payment method is required to use `Meta-Llama-3.3-70B-Instruct`",
            "stream err".into(),
        );
        assert!(matches!(e, ProviderError::Capability(_)));
        assert!(e.is_permanent());
    }

    /// OpenRouter gates some models to approved integrations. It arrives as an auth-shaped error,
    /// so before this it classified as `Auth` and killed the turn — but no key fixes it and no
    /// retry succeeds. It must EXCLUDE the model and fail over, like any other incapability.
    #[test]
    fn contract_openrouter_agentic_harness_gate_is_a_capability_failure() {
        let e = classify_text(
            "thinkingmachines/inkling-small:free is only available on agentic harnesses. \
             Try plugging it into a coding agent or productivity app listed on https://openrouter.ai",
            "auth err".into(),
        );
        assert!(matches!(e, ProviderError::Capability(_)), "got {e:?}");
        assert!(e.is_permanent());
    }

    /// Regression guard, NOT a fix: OpenRouter's billing wall already classified correctly via the
    /// existing "payment required" marker. Pinned because the reported turn failure quoted this
    /// exact string, and the real defect was downstream (nothing to fail over to), not here.
    #[test]
    fn contract_openrouter_billing_wall_is_a_capability_failure() {
        let e = classify_text(
            "Payment required to access this resource. Visit your billing tab.",
            "402".into(),
        );
        assert!(matches!(e, ProviderError::Capability(_)), "got {e:?}");
        assert!(e.is_permanent());
    }

    #[test]
    fn contract_webstream_cause_with_embedded_json_is_classified_structurally() {
        // The streaming `cause` often embeds the JSON body after a prefix — extract + classify it.
        let cause = "Web stream error. Body: {\"error\":{\"code\":429,\"status\":\"RESOURCE_EXHAUSTED\",\"message\":\"slow down\"}}";
        let v = parse_embedded_json(cause).expect("embedded json found");
        assert!(matches!(
            classify_error_body(&v),
            Some(ProviderError::RateLimited { .. })
        ));
    }

    #[test]
    fn json_status_code_accepts_int_and_numeric_string_only() {
        assert_eq!(json_status_code(&json!(429)), Some(429));
        assert_eq!(json_status_code(&json!("503")), Some(503));
        assert_eq!(json_status_code(&json!("rate_limit_exceeded")), None);
        assert_eq!(json_status_code(&json!(20000)), None); // out of range
    }

    #[test]
    fn classify_error_body_returns_none_for_unrecognized_shape() {
        // A body with no recognizable typed signal → None so the caller falls back to text scanning.
        let v = json!({"weird":"shape","detail":123});
        assert!(classify_error_body(&v).is_none());
    }

    // --- tool_recovery contract tests: the exact per-provider leak formats ---

    #[test]
    fn contract_tool_recovery_known_leak_formats() {
        use crate::recover_text_tool_calls;
        // Gemini-style <invoke> leak.
        let (c, _) = recover_text_tool_calls(
            "<invoke name=\"shell\"><parameter name=\"command\">ls</parameter></invoke>",
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "shell");
        // Qwen/ollama-style <tool_call> JSON leak.
        let (c, _) = recover_text_tool_calls(
            "<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"x\"}}</tool_call>",
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "read_file");
        // Llama/Groq-style <function=…> leak, optionally wrapped in <tool_call>.
        let (c, _) = recover_text_tool_calls(
            "<tool_call><function=shell>{\"command\":\"ls\"}</function></tool_call>",
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "shell");
    }
}

#[cfg(test)]
mod headroom_routing_tests {
    use super::*;
    use genai::adapter::AdapterKind;

    fn target(kind: AdapterKind, endpoint: &str, auth: AuthData) -> ServiceTarget {
        ServiceTarget {
            endpoint: Endpoint::from_owned(endpoint.to_string()),
            auth,
            model: ModelIden::new(kind, "m"),
        }
    }

    #[test]
    fn openai_wire_targets_become_a_proxy_override_with_the_upstream_header() {
        let st = target(
            AdapterKind::Groq,
            "https://api.groq.com/openai/v1/",
            AuthData::from_single("sk-1"),
        );
        let routed = route_via_headroom_at(st, "http://127.0.0.1:8787");
        let AuthData::RequestOverride { url, headers } = routed.auth else {
            panic!("expected a request override");
        };
        assert_eq!(url, "http://127.0.0.1:8787/v1/chat/completions");
        let hs = format!("{headers:?}");
        assert!(hs.contains("Bearer sk-1"), "{hs}");
        assert!(hs.contains("https://api.groq.com/openai/v1"), "{hs}");
    }

    #[test]
    fn anthropic_and_gemini_swap_the_endpoint_only() {
        let a = route_via_headroom_at(
            target(
                AdapterKind::Anthropic,
                "https://api.anthropic.com/v1/",
                AuthData::from_env("X"),
            ),
            "http://p:1",
        );
        assert_eq!(a.endpoint.base_url(), "http://p:1/v1/");
        assert!(matches!(a.auth, AuthData::FromEnv(_)));
        let g = route_via_headroom_at(
            target(
                AdapterKind::Gemini,
                "https://generativelanguage.googleapis.com/v1beta/",
                AuthData::from_env("X"),
            ),
            "http://p:1",
        );
        assert_eq!(g.endpoint.base_url(), "http://p:1/v1beta/");
    }

    #[test]
    fn unroutable_targets_go_direct() {
        // Responses-API adapter: the proxy would need a different route; leave it alone.
        let st = target(
            AdapterKind::OpenCodeGo,
            "https://opencode.ai/zen/v1/",
            AuthData::from_single("k"),
        );
        let routed = route_via_headroom_at(st, "http://p:1");
        assert_eq!(routed.endpoint.base_url(), "https://opencode.ai/zen/v1/");
        // An env-var key that is not set cannot be forwarded as a bearer: go direct.
        let st = target(
            AdapterKind::OpenAI,
            "https://api.openai.com/v1/",
            AuthData::from_env("FORGE_TEST_UNSET_KEY_VAR"),
        );
        let routed = route_via_headroom_at(st, "http://p:1");
        assert_eq!(routed.endpoint.base_url(), "https://api.openai.com/v1/");
    }
}
