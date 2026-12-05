//! Provider error classification, retry timing, and capability policy.

use super::*;

pub(super) fn classify_genai_error(err: &genai::Error) -> ProviderError {
    let classified = classify_genai_error_unlogged(err);
    if classified.is_rate_limited() {
        // The chat shows a one-line reason; the provider's whole answer goes here. The error's
        // Display carries status and body only, never request headers or credentials.
        let full = err.to_string();
        let full: String = full.chars().take(4000).collect();
        tracing::warn!(error = %full, "provider rate limit");
    }
    classified
}

fn classify_genai_error_unlogged(err: &genai::Error) -> ProviderError {
    use genai::webc::Error as WebcError;
    match err {
        genai::Error::HttpError { status, body, .. } => classify_status(
            status.as_u16(),
            err.to_string(),
            body,
            parse_retry_after_body(body),
        ),
        genai::Error::WebModelCall { webc_error, .. }
        | genai::Error::WebAdapterCall { webc_error, .. } => match webc_error {
            WebcError::ResponseFailedStatus {
                status,
                body,
                headers,
            } => {
                // `Retry-After` header (delta-seconds), else the body's `retryDelay`.
                let retry_after = headers
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| {
                        let t = v.trim();
                        t.parse::<u64>()
                            .ok()
                            .map(std::time::Duration::from_secs)
                            .or_else(|| parse_secs(t).and_then(duration_from_secs))
                    })
                    .or_else(|| parse_retry_after_body(body));
                let typed_body = bedrock_error::body_with_error_type(
                    headers
                        .get("x-amzn-errortype")
                        .and_then(|v| v.to_str().ok()),
                    body,
                );
                classify_status(status.as_u16(), err.to_string(), &typed_body, retry_after)
            }
            other => {
                let note = forge_config::headroom_route()
                    .map(|proxy| {
                        format!(" (routed via the Headroom proxy at {proxy} — is it running?)")
                    })
                    .unwrap_or_default();
                ProviderError::Unavailable(format!("{}{note}", short(&other.to_string())))
            }
        },
        // Streaming path: genai gives no typed HTTP status, only a string. Prefer a STRUCTURED read
        // when the cause is (or embeds) a JSON error body — classify on `error.code`/`error.status`/
        // `error.type` instead of substring-guessing — and fall back to text scanning otherwise.
        genai::Error::WebStream { cause, error, .. } => {
            // WebStream boxes the initial HTTP failure (including status + response body). Preserve
            // that typed error instead of collapsing it to a generic stream outage; cache-field
            // compatibility fallback and normal 4xx/429/5xx classification both depend on it.
            if let Some(inner) = error.downcast_ref::<genai::Error>() {
                classify_genai_error_unlogged(inner)
            } else {
                parse_embedded_json(cause)
                    .as_ref()
                    .and_then(classify_error_body)
                    .unwrap_or_else(|| classify_text(cause, err.to_string()))
            }
        }
        // In-stream error event with a STRUCTURED JSON body — classify on its typed fields first.
        genai::Error::ChatResponse { body, .. } => classify_error_body(body)
            .unwrap_or_else(|| classify_text(&body.to_string(), err.to_string())),
        // A bad/truncated stream chunk — transient, worth trying elsewhere.
        genai::Error::StreamParse { .. } => ProviderError::Unavailable(short(&err.to_string())),
        other => {
            let s = other.to_string();
            // A genai "Resolver error" (adapter/auth couldn't be built — almost always a missing
            // API key) is PERMANENT for this turn: retrying dispatches the same keyless model and
            // fails identically. Class it as Auth so the mesh EXCLUDES it (long bench + periodic
            // re-probe) instead of surfacing the raw "Resolver error for model 'groq::…'" and, on
            // the last-resort path, re-benching it forever.
            if is_auth_config_failure(&s) {
                ProviderError::Auth(short(&s))
            } else {
                ProviderError::Request(short(&s))
            }
        }
    }
}

/// Classify a provider error from its STRUCTURED JSON body — the typed signal genai exposes on the
/// `ChatResponse` stream-error path (and that some providers embed in a `WebStream` cause) — instead
/// of substring-matching the stringified form. Reads the shapes real providers actually emit:
///   - a numeric HTTP-ish `error.code` (OpenAI/Gemini `429`) → reuse [`classify_status`] (most
///     reliable: the same code-based path the typed HTTP errors take);
///   - Google's `error.status` enum (`RESOURCE_EXHAUSTED` / `UNAUTHENTICATED` / `UNAVAILABLE` / …);
///   - OpenAI/Anthropic string `error.code` / `error.type` (`rate_limit_exceeded`,
///     `insufficient_quota`, `rate_limit_error`, `overloaded_error`, `authentication_error`, …).
///
/// Returns `None` when the body isn't one of these shapes, so the caller falls back to text scanning.
/// A provider tweaking its prose no longer silently breaks classification — the typed field still
/// carries the signal, and the per-provider contract tests assert each shape.
pub(super) fn classify_error_body(body: &serde_json::Value) -> Option<ProviderError> {
    let err = body.get("error").unwrap_or(body);
    let raw = body.to_string();
    let msg = err
        .get("message")
        .and_then(|m| m.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| raw.clone());
    if bedrock_profile_blip(&raw) {
        return Some(ProviderError::Unavailable(short(&msg)));
    }
    // A typed Bedrock exception names the failure outright — more reliable than its prose.
    if let Some(kind) = bedrock_error::exception_kind(err) {
        return Some(bedrock_error::classify(
            &kind,
            short(&msg),
            parse_retry_after_body(&raw),
        ));
    }
    // Permanent incapability / payment markers win first (mirrors `classify_status`' ordering), so a
    // "requires more credits" / "function calling not supported" body is EXCLUDED, not retried.
    if is_capability_failure(&raw) {
        return Some(ProviderError::Capability(short(&msg)));
    }
    // Same precedence on the structured stream-error path: groq's `code` here is the STRING
    // `model_not_found`, which `json_status_code` can't read and no code/type branch below claims,
    // so without this the body fell through to text scanning and came back `Unavailable`.
    if is_model_access_failure(&raw) {
        return Some(ProviderError::NoModelAccess(short(&msg)));
    }
    // 1. Numeric HTTP code — delegate to the shared status classifier (handles 402/429/401/5xx/…).
    if let Some(code) = err.get("code").and_then(json_status_code) {
        return Some(classify_status(
            code,
            msg,
            &raw,
            parse_retry_after_body(&raw),
        ));
    }
    let m = short(&msg);
    // 2. Google RPC status enum.
    if let Some(status) = err.get("status").and_then(|s| s.as_str()) {
        match status {
            "RESOURCE_EXHAUSTED" => {
                return Some(ProviderError::RateLimited {
                    message: m,
                    retry_after: parse_retry_after_body(&raw).filter(|_| !quota_is_exhausted(&raw)),
                })
            }
            "UNAUTHENTICATED" | "PERMISSION_DENIED" => return Some(ProviderError::Auth(m)),
            "UNAVAILABLE" | "INTERNAL" | "DEADLINE_EXCEEDED" => {
                return Some(ProviderError::Unavailable(m))
            }
            _ => {}
        }
    }
    // 3. OpenAI/Anthropic string code or type.
    let code_type = err
        .get("code")
        .and_then(|c| c.as_str())
        .or_else(|| err.get("type").and_then(|t| t.as_str()));
    if let Some(ct) = code_type {
        let l = ct.to_lowercase();
        if l.contains("rate_limit")
            || l.contains("resource_exhausted")
            || l.contains("overloaded")
            // Alibaba's string code (`Throttling.AllocationQuota`) on the streaming path, where no
            // numeric status reaches us.
            || l.contains("throttling")
        {
            return Some(ProviderError::RateLimited {
                message: m,
                retry_after: parse_retry_after_body(&raw),
            });
        }
        if l.contains("insufficient_quota") || l.contains("billing") || l.contains("payment") {
            return Some(ProviderError::Capability(m));
        }
        if l.contains("authentication")
            || l.contains("invalid_api_key")
            || l.contains("unauthorized")
            || l.contains("permission")
        {
            return Some(ProviderError::Auth(m));
        }
    }
    None
}

/// Read a JSON value as an HTTP status code: an integer (`429`) or a numeric string (`"429"`),
/// bounded to a plausible 1xx–5xx range so a random `code: 0` / `code: 20000` isn't misread.
pub(super) fn json_status_code(v: &serde_json::Value) -> Option<u16> {
    v.as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u16>().ok()))
        .filter(|c| (100..=599).contains(c))
}

/// Best-effort extract a JSON error body from a free-text stream `cause`: the cause is the whole
/// JSON, or has one embedded (`...Body: {…}`). Returns the parsed value when found.
pub(super) fn parse_embedded_json(cause: &str) -> Option<serde_json::Value> {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(cause.trim()) {
        return Some(v);
    }
    let start = cause.find('{')?;
    let end = cause.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(&cause[start..=end]).ok()
}

/// Markers of a no-credentials / misconfigured-provider failure (genai's resolver couldn't build
/// the adapter, or the provider rejected an absent key). Treated as [`ProviderError::Auth`] —
/// permanent for the session, so the model is excluded rather than benched-and-retried.
pub(super) fn is_auth_config_failure(text: &str) -> bool {
    let l = text.to_lowercase();
    l.contains("resolver error")
        || l.contains("no auth")
        || l.contains("missing api key")
        || l.contains("no api key")
        || l.contains("api key not")
        || l.contains("requires an api key")
        || l.contains("requires api key")
}

pub(super) use crate::error::is_transport_failure;

/// An id with no `provider::` prefix that matches none of genai's name patterns (`gpt-*`,
/// `claude-*`, `gemini-*`, …). genai sends such an id to its Ollama fallback, which Forge points at
/// the local Ollama server.
pub fn falls_back_to_local_ollama(model: &str) -> bool {
    use genai::adapter::AdapterKind;
    !model.contains("::") && matches!(AdapterKind::from_model(model), Ok(AdapterKind::Ollama))
}

/// A bare model id nothing recognises, whose request found no server: the id is wrong, not the
/// network. Waiting does not help (the pinned-outage backoff would wait seconds before the second
/// identical failure), so this is the same permanent "this model is not callable" verdict a
/// provider's own 404 gets. Every other error passes through unchanged.
pub(crate) fn explain_unrecognized_model(model: &str, error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Unavailable(message)
            if falls_back_to_local_ollama(model) && is_transport_failure(&message) =>
        {
            let host =
                std::env::var("OLLAMA_HOST").unwrap_or_else(|_| "http://localhost:11434".into());
            tracing::warn!(model, %message, "unrecognized model id fell back to local Ollama, which did not answer");
            ProviderError::NoModelAccess(format!(
                "'{model}' is not a model id Forge recognizes, and no local Ollama answered at {host}"
            ))
        }
        other => other,
    }
}

/// A 429 whose quota is per-day or flat-out zero (a free-tier model that's disabled, like
/// Gemini's `limit: 0`). The server still hands back a tiny `retryDelay` (e.g. 7s), but retrying
/// in 7s just fails again and thrashes — so we drop that hint and let the longer default bench
/// apply. Genuine per-minute limits (no such marker) keep their short delay.
pub(super) fn quota_is_exhausted(s: &str) -> bool {
    let l = s.to_lowercase();
    l.contains("limit: 0") || l.contains("perday") || l.contains("per day") || l.contains("per-day")
}

/// Markers of a TRANSIENT provider-side throttle that would otherwise be read as permanent.
///
/// Alibaba Model Studio answers a per-minute throughput throttle with HTTP 429 and code
/// `Throttling.AllocationQuota` ("Allocated quota exceeded"), and its OpenAI-compatible shape
/// carries `insufficient_quota` — a permanent marker in [`is_capability_failure`]. Classifying
/// that as [`ProviderError::Capability`] excludes the model for days over a limit that clears in
/// under a minute, and skips the rate-limit backoff a pinned turn depends on. The subscription
/// quota was 96% unused when this was first observed.
pub(super) fn is_transient_throttle(text: &str) -> bool {
    let l = text.to_lowercase();
    l.contains("throttling.allocationquota")
        || l.contains("allocated quota exceeded")
        || l.contains("requests throttling triggered")
        || l.contains("throttling.ratequota")
}

/// Markers of a provider rejecting the SHAPE OF THE TRANSCRIPT rather than reporting anything
/// about its own health: it cannot accept a conversation whose earlier turns were produced by a
/// different model family.
///
/// The live defect: Gemini 3 requires a `thoughtSignature` on every `functionCall` part it is sent
/// back, and answers a replayed transcript whose tool calls came from claude/gpt/agy with HTTP 400
/// "Function call is missing a thought_signature in functionCall parts". A generic 400 falls
/// through [`classify_status`] to the non-retryable [`ProviderError::Request`], which ENDS THE TURN
/// — a mid-turn failover into Gemini killed a running agent turn outright. Retrying this model
/// with the same transcript fails identically, but every other model is still fine, so this is a
/// per-model [`ProviderError::Capability`]: exclude the model, keep failing over.
pub(super) fn is_transcript_compat_failure(text: &str) -> bool {
    let l = text.to_lowercase();
    const MARKERS: &[&str] = &[
        "thought_signature",
        "thoughtsignature",
        "thought signature",
        "missing signature",
        "invalid signature",
        "signature is required",
        "unsupported content part",
        "unsupported part type",
        "unsupported message part",
        "unsupported content block",
    ];
    MARKERS.iter().any(|m| l.contains(m))
}

/// Markers of a PERMANENT, model-specific incapability — this model can never serve Forge's
/// tool-using turns, or the account can't afford it. These errors recur identically on every
/// call, so the model is *excluded* rather than benched-and-retried (the source of the
/// "every model is failing" churn). Checked against the raw error body, which carries the
/// provider's real message even when the HTTP status is generic (400/404).
pub(super) fn is_capability_failure(text: &str) -> bool {
    // A transient throttle can carry a marker that otherwise reads as permanent, so it has to be
    // ruled out before the permanent markers below — see [`is_transient_throttle`].
    if is_transient_throttle(text) {
        return false;
    }
    let l = text.to_lowercase();
    // Standalone markers that unambiguously mean "this model can't serve us".
    const MARKERS: &[&str] = &[
        // OpenRouter: no provider endpoint exposes tool use for this model.
        "no endpoints found that support tool use",
        // A gateway that cannot speak the wire protocol we chose for this model (400).
        "does not support this protocol",
        // OpenRouter / generic: feature explicitly unsupported.
        "does not support feature: function-calling",
        // MiniMax (via opencode_go): rejects our tool payload outright.
        "function name or parameters is empty",
        // Account can't afford the request (OpenRouter 402 free tier).
        "requires more credits",
        "can only afford",
        "insufficient credit",
        "insufficient_quota",
        // A 402 surfaced via the STREAMING path (no typed HTTP status) — e.g. SambaNova:
        // "A payment method is required to use `<model>`". Permanent for this key, so EXCLUDE the
        // model rather than benching + retrying it as a transient outage (the churn dogfooding hit).
        "payment required",
        "payment method is required",
        "payment_required",
        "payment method to continue",
        "add a payment method",
        // Gemini / Antigravity preview models are single-turn only: they reject Forge's multi-turn
        // agentic conversation with "Multiturn chat is not enabled for models/<name>". This is a
        // permanent per-model incapability (never recovers on retry), so EXCLUDE the model + fail
        // over to a capable one instead of failing the whole turn — mesh auto-rotation dogfooding
        // hit this: a session routed to antigravity-preview died with a hard turn failure.
        "multiturn chat is not enabled",
        "multi-turn chat is not enabled",
        // OpenRouter gates some models to approved integrations: "<model> is only available on
        // agentic harnesses. Try plugging it into a coding agent or productivity app listed on
        // https://openrouter.ai/...". It arrives as a 401/403, so without this it classified as
        // Auth and killed the turn outright instead of excluding the model and failing over —
        // there is no key that fixes it, and no retry that succeeds.
        "only available on agentic harnesses",
        "available on agentic harnesses",
    ];
    if MARKERS.iter().any(|m| l.contains(m)) {
        return true;
    }
    // Tool/function-calling unsupported, robust to punctuation/wording: a tool-or-function term
    // co-occurring with a "not supported / does not support" phrase. Catches e.g.
    // "`tool calling` is not supported with this model" and "model does not support tool use".
    //
    // PROXIMITY-gated: the two terms must be NEAR each other (same clause), not merely both present
    // somewhere in the body. Anywhere-co-occurrence produced false positives — e.g. "tool use works
    // fine, but JSON/structured-output mode is not supported" would wrongly mark the model as
    // permanently incapable of tool calling and exclude it for a week.
    const TOOL_TERMS: &[&str] = &[
        "tool calling",
        "tool use",
        "tool_use",
        "tool calls",
        "function calling",
        "function-calling",
        "function call",
        // Ollama: "registry.ollama.ai/library/<m> does not support tools".
        "support tools",
        "supports tools",
    ];
    const UNSUPPORTED_TERMS: &[&str] = &[
        "not supported",
        "does not support",
        "isn't supported",
        "unsupported",
    ];
    const PROXIMITY: usize = 60;
    // vLLM's "\"auto\" tool choice requires --enable-auto-tool-choice ..." carries no
    // "unsupported" phrase, so the proximity rule cannot see it.
    if l.contains("tool choice requires") || l.contains("enable-auto-tool-choice") {
        return true;
    }
    let tool_positions: Vec<usize> = TOOL_TERMS
        .iter()
        .flat_map(|t| l.match_indices(t).map(|(i, _)| i))
        .collect();
    if tool_positions.is_empty() {
        return false;
    }
    UNSUPPORTED_TERMS.iter().any(|u| {
        l.match_indices(u).any(|(up, _)| {
            tool_positions.iter().any(|&tp| {
                let (lo, hi) = if tp <= up { (tp, up) } else { (up, tp) };
                hi - lo <= PROXIMITY
            })
        })
    })
}

/// Markers of a model this ACCOUNT cannot call: the id was never valid, was decommissioned, or is
/// gated behind a tier this key doesn't have. Distinct from [`is_capability_failure`] — the model
/// isn't refusing our payload, it simply isn't reachable on this key — and from a rate limit,
/// which clears on its own.
///
/// The live defect this exists for: groq answers a decommissioned id with HTTP 404 and
/// `{"error":{"message":"The model \`llama-3.3-70b-versatile\` does not exist or you do not have
/// access to it.","code":"model_not_found"}}`. No marker below matched, no capability marker
/// matched, and 404 fell through [`classify_status`]'s catch-all to [`ProviderError::Request`] —
/// which is neither retryable nor benched, so nothing was ever written to `model_health` and the
/// mesh went on selecting the model on every subsequent turn.
///
/// Deliberately narrow: each marker names a MODEL, so a mistyped base URL or an unrelated 404 on
/// some other route is not read as a dead model and does not exclude one.
pub(super) fn is_model_access_failure(text: &str) -> bool {
    let l = text.to_lowercase();
    const MARKERS: &[&str] = &[
        // The OpenAI-compatible `model_not_found` body (groq, openai, together, fireworks, …).
        "does not exist or you do not have access",
        "does not exist or you don't have access",
        "model_not_found",
        "model not found",
        "model does not exist",
        "no such model",
        "unknown model",
        // OpenRouter rejects an unrecognised id with "<id> is not a valid model ID".
        "is not a valid model",
        "invalid model id",
        // The same refusal in other providers' words: DeepSeek's 400 `Model Not Exist`, Mistral's
        // `Invalid model: x`, Gemini's `models/x is not found for API version v1beta`, Ollama's
        // `model "x" not found, try pulling it first`, Together's `Unable to access model x`, xAI's
        // `The model x does not exist or your team ...` and Azure's `DeploymentNotFound`.
        "model not exist",
        "invalid model:",
        "is not found for api version",
        "not found, try pulling it first",
        "unable to access model",
        "model_not_available",
        // SubQ: 403 `model_not_allowed` — this key may not call this model.
        "model_not_allowed",
        "does not exist or your team",
        "deploymentnotfound",
    ];
    if MARKERS.iter().any(|m| l.contains(m)) {
        return true;
    }
    // Anthropic's typed 404 (`"type": "not_found_error"`) carries no prose marker of its own, so it
    // only counts when the body actually names a model.
    l.contains("not_found_error") && l.contains("model")
}

/// SubQ answers an exhausted balance with 402 `insufficient_credits`. The fix is a top-up on the
/// account, not a different model, and it clears the moment credit lands — so it is read like a bad
/// key (provider-wide exclusion with a periodic re-probe), not as the model being incapable.
pub(super) fn is_account_out_of_credit(text: &str) -> bool {
    text.to_lowercase().contains("insufficient_credits")
}

/// SubQ's 429 `model_rejected_request`: the model is busy, not refusing us. Wait and retry.
pub(super) fn is_model_busy(text: &str) -> bool {
    text.to_lowercase().contains("model_rejected_request")
}

/// Classify from an HTTP status code. `body` is the raw provider response (inspected for
/// capability markers that a generic 400/404 status hides); `message` is the shortened display
/// string for the UI.
pub(super) fn classify_status(
    code: u16,
    message: String,
    body: &str,
    retry_after: Option<std::time::Duration>,
) -> ProviderError {
    let exhausted = quota_is_exhausted(&message) || quota_is_exhausted(body);
    // Prefer the provider's JSON error message over genai's generic "HTTP error" wrapper. Besides
    // producing useful diagnostics, this preserves optional-field names such as
    // `prompt_cache_key`, which lets the caller safely retry a strict compatible endpoint without
    // that optimization.
    let provider_message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            let error = value.get("error").unwrap_or(&value);
            error
                .get("message")
                .or_else(|| value.get("message"))
                .or_else(|| error.get("detail"))
                .or_else(|| value.get("detail"))
                .and_then(|message| message.as_str())
                .map(str::to_string)
        });
    let message = short(provider_message.as_deref().unwrap_or(&message));
    if bedrock_profile_blip(body) || bedrock_profile_blip(&message) {
        return ProviderError::Unavailable(message);
    }
    let typed_error = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("error").and_then(bedrock_error::exception_kind));
    if let Some(kind) = typed_error {
        return bedrock_error::classify(&kind, message, retry_after.filter(|_| !exhausted));
    }
    if !(401..=403).contains(&code) && is_gateway_route_failure(body, &message) {
        return gateway_route_error(
            code,
            body,
            &message,
            provider_message.as_deref(),
            retry_after,
        );
    }
    if is_account_out_of_credit(body) || is_account_out_of_credit(&message) {
        return ProviderError::Auth(format!("account is out of credits: {message}"));
    }
    if is_model_busy(body) || is_model_busy(&message) {
        return ProviderError::Overloaded {
            status: code,
            reason: "model_rejected_request".to_string(),
            message,
            retry_after,
        };
    }
    // A permanent incapability (no tool support / unaffordable) regardless of status code: 402
    // is always "can't afford", and 400/404 bodies often carry "tool calling not supported".
    if code == 402
        || model_endpoint_is_missing(code, body)
        || is_capability_failure(body)
        || is_capability_failure(&message)
        || is_transcript_compat_failure(body)
        || is_transcript_compat_failure(&message)
    {
        return ProviderError::Capability(message);
    }
    // A model this account cannot call, whatever status the provider chose to hang it on (groq and
    // OpenAI use 404, some gateways 400, some 403). Checked before the status table below, which
    // would otherwise file 404 under the never-benched `Request` catch-all and 403 under a
    // provider-wide `Auth` exclusion — the credential is fine, only this model id is dead.
    if is_model_access_failure(body) || is_model_access_failure(&message) {
        return ProviderError::NoModelAccess(message);
    }
    match code {
        // 413 is how a tokens-per-minute cap (groq) or a small gateway body limit reports an
        // over-size request. Filing it under the non-failover `Request` catch-all ended the turn on
        // the first model while healthy fallbacks sat unused.
        429 | 413 => ProviderError::RateLimited {
            message,
            retry_after: retry_after.filter(|_| !exhausted),
        },
        401 | 403 => ProviderError::Auth(message),
        500..=599 => match overload_reason(code, body, &message, retry_after) {
            Some(reason) => ProviderError::Overloaded {
                status: code,
                reason,
                message: overload_message(provider_message.as_deref().unwrap_or(&message)),
                retry_after,
            },
            None => ProviderError::Unavailable(message),
        },
        _ => ProviderError::Request(message),
    }
}

/// Bedrock answers `ResourceNotFoundException: Inference Profile ARN not found` now and then for a
/// cross-region profile that exists and served the previous call — a routing blip, not a missing
/// model. Read as a dead model id it failed the whole turn on `global.moonshotai.kimi-k3` after a
/// dozen good calls in the same session (2026-09-23); others see it on about 1 call in 9.
pub(super) fn bedrock_profile_blip(text: &str) -> bool {
    text.to_ascii_lowercase()
        .contains("inference profile arn not found")
}

/// NVIDIA's hosted NIM catalog maps model ids to account-scoped NVCF function ids. Catalog churn
/// can leave a cached model pointing at a removed function; the endpoint then returns a 404 such
/// as `Function '<uuid>': Not found for account '<id>'`. That is a model-specific incapability,
/// not a malformed turn: bench this stale model and let the mesh try another candidate.
pub(super) fn model_endpoint_is_missing(code: u16, body: &str) -> bool {
    if code != 404 {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("not found for account")
        && (lower.contains("function '")
            || lower.contains("function \"")
            || lower.contains("model"))
}

/// Classify from a free-text error (the streaming case, where genai gives no typed status).
pub(super) fn classify_text(text: &str, message: String) -> ProviderError {
    let lower = text.to_lowercase();
    let has = |needle: &str| lower.contains(needle);
    // retry_after is parsed from the full `text` before the message is shortened; a per-day /
    // zero quota drops the (useless) tiny delay so the longer default bench applies.
    let retry_after = parse_retry_after_body(text).filter(|_| !quota_is_exhausted(text));
    let message = short(&message);
    if bedrock_profile_blip(text) {
        return ProviderError::Unavailable(message);
    }
    if is_gateway_route_failure(text, "") {
        return gateway_route_error(503, text, &message, None, retry_after);
    }
    if is_account_out_of_credit(text) {
        return ProviderError::Auth(format!("account is out of credits: {message}"));
    }
    if is_model_busy(text) {
        return ProviderError::Overloaded {
            status: 429,
            reason: "model_rejected_request".to_string(),
            message,
            retry_after,
        };
    }
    // Permanent incapability first — a streamed "tool calling is not supported" / "402 requires
    // more credits" must NOT be mistaken for a transient dropped stream (the misclassification
    // bug that benched-and-retried dead models forever).
    if is_capability_failure(text) || is_transcript_compat_failure(text) {
        ProviderError::Capability(message)
    } else if is_model_access_failure(text) {
        ProviderError::NoModelAccess(message)
    } else if has_status_429(&lower)
        || has("resource_exhausted")
        || has("rate limit")
        || has("too many requests")
        || has("throttl")
        || quota_limit_wording(&lower)
    {
        ProviderError::RateLimited {
            message,
            retry_after,
        }
    } else if has(" 401") || has(" 403") || has("unauthorized") || has("permission denied") {
        ProviderError::Auth(message)
    } else if is_auth_config_failure(text) {
        // No-credentials / resolver failure surfaced via the streaming path — permanent (excluded),
        // not a transient outage.
        ProviderError::Auth(message)
    } else if is_transport_failure(text) {
        // The stream wrapper's first line only names the model; the cause is what says the endpoint
        // never answered, and the caller needs it to tell "unreachable" from "refused".
        ProviderError::Unavailable(short(&format!("could not connect: {}", text.trim())))
    } else {
        // A dropped/5xx stream — treat as a transient provider problem worth failing over.
        ProviderError::Unavailable(message)
    }
}

/// Whether `lower` carries a standalone HTTP 429 status, as opposed to `429` inside a request id
/// (`1b429e3f-…`), a byte or token count (`429 tokens`, `1,429`), a version or a timestamp. The old
/// substring test read all of those as a rate limit and sent a pinned turn through six backoffs.
pub(super) fn has_status_429(lower: &str) -> bool {
    const UNITS: &[&str] = &[
        "token", "byte", "char", "ms", "sec", "second", "kb", "mb", "gb", "item", "line", "word",
    ];
    let bytes = lower.as_bytes();
    lower.match_indices("429").any(|(i, _)| {
        let before = lower[..i].chars().next_back();
        let rest = &lower[i + 3..];
        let after = rest.chars().next();
        // A neighbour that glues the digits to an id or a longer number.
        let glued =
            |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || "-_/#".contains(c));
        // `1,429` / `4.29` / `429.5`: a digit on the far side of a separator.
        let before_number =
            matches!(before, Some(',' | '.')) && i >= 2 && bytes[i - 2].is_ascii_digit();
        let after_number = matches!(after, Some(',' | '.'))
            && rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit);
        if glued(before) || glued(after) || before_number || after_number {
            return false;
        }
        let next_word: String = rest
            .trim_start()
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect();
        !UNITS.iter().any(|u| next_word.starts_with(u))
    })
}

/// `quota` only counts as a rate limit when the same breath says it was exceeded, exhausted or
/// limited. A bare `quota` is just as often a file, a setting or a billing page.
pub(super) fn quota_limit_wording(lower: &str) -> bool {
    const WORDING: &[&str] = &[
        "exceed", "exhaust", "limit", "reached", "deplet", "too many",
    ];
    const WINDOW: usize = 40;
    lower.match_indices("quota").any(|(i, _)| {
        let start = floor_boundary(lower, i.saturating_sub(WINDOW));
        let end = floor_boundary(lower, (i + 5 + WINDOW).min(lower.len()));
        let near = &lower[start..end];
        WORDING.iter().any(|w| near.contains(w))
    })
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Scan an error body for a cooldown: Gemini's `"retryDelay": "37s"` or a `retry in 37.04s`
/// phrase. Returns the first match.
pub(super) fn parse_retry_after_body(body: &str) -> Option<std::time::Duration> {
    let lower = body.to_lowercase();
    for marker in ["retrydelay", "retry in", "retry after", "please retry in"] {
        if let Some(idx) = lower.find(marker) {
            if let Some(d) = parse_secs(&lower[idx + marker.len()..]).and_then(duration_from_secs) {
                return Some(d);
            }
        }
    }
    None
}

/// Build a `Duration` from a parsed seconds value, REJECTING non-finite / negative / absurd values
/// instead of panicking. `Duration::from_secs_f64` panics on NaN, infinity, a negative, or a value
/// too large to represent — an adversarial 429 body (`"retryDelay":"99999999999999999999s"`) would
/// otherwise crash the error-classification / failover path. Caps at a day; no sane cooldown is
/// longer, and clamping keeps a bogusly-huge hint from parking a model out of rotation forever.
pub(super) fn duration_from_secs(secs: f64) -> Option<std::time::Duration> {
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    std::time::Duration::try_from_secs_f64(secs.min(86_400.0)).ok()
}

/// Pull the first floating-point number out of `s` (skipping leading quotes/colons/spaces),
/// e.g. `": \"37.04s\""` → `37.04`. Stops at the first non-numeric char after digits.
pub(super) fn parse_secs(s: &str) -> Option<f64> {
    let mut num = String::new();
    let mut started = false;
    for c in s.chars() {
        // Accept a leading decimal point (`.5s`) too, and at most one dot.
        if c.is_ascii_digit() || (c == '.' && !num.contains('.')) {
            num.push(c);
            started = true;
        } else if started {
            break;
        } else if c == '"' || c == ':' || c == '=' || c.is_ascii_whitespace() {
            // Skip whitespace too (incl. `\n`/`\t`) — pretty-printed JSON puts a newline between the
            // key and value (`"retryDelay":\n  "37s"`), which used to abort the parse and drop the hint.
            continue;
        } else {
            // a non-numeric, non-separator char before any digit — give up.
            return None;
        }
    }
    num.parse::<f64>().ok()
}

#[cfg(test)]
mod tests;
