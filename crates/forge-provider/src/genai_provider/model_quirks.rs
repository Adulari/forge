//! Per-model and per-endpoint policy: embedding failure finality, Qwen thinking budgets and
//! OpenCode Go wrong-wire-format detection.

use super::*;

/// Whether a failed embedding call fails the same way on every retry in this process: a rejection
/// of the request itself (a retired model, a missing credential, a malformed call), not a rate
/// limit or an outage.
pub(crate) fn embed_failure_is_final(err: &genai::Error) -> bool {
    let classified = classify_genai_error(err);
    classified.is_permanent() || matches!(classified, ProviderError::Request(_))
}

/// Qwen 3.8 Max Preview is thinking-only on the Token Plan endpoint (the API rejects
/// `enable_thinking=false`). Bound its private reasoning phase independently from the answer/tool
/// payload so a difficult coding turn cannot spend many minutes re-planning before its first tool
/// call. This is deliberately *not* `max_tokens`: the final response remains at the model's native
/// output limit.
pub(super) fn qwencloud_thinking_budget(effort: Option<EffortLevel>) -> u32 {
    match effort.unwrap_or(EffortLevel::Medium) {
        EffortLevel::Low => 1_024,
        EffortLevel::Medium => 4_096,
        EffortLevel::High => 8_192,
        EffortLevel::XHigh | EffortLevel::WhiteHot => 16_384,
    }
}

/// The failure shape OpenCode Go returns when a model is sent to the wrong wire format: an
/// immediate 5xx (`Unavailable`) or 401 (`Auth`) with no useful body. Rate limits, capability
/// and access failures are real answers about the model and must not trigger endpoint learning.
pub(super) fn opencode_go_wrong_endpoint(error: &ProviderError) -> bool {
    matches!(
        error,
        ProviderError::Unavailable(_) | ProviderError::Auth(_)
    )
}

/// SubQ counts reasoning inside `max_tokens`, so a small cap (a recap or suggestion call, or a low
/// `mesh.max_output_tokens`) can be eaten whole by thinking and come back as `content: null` with
/// `finish_reason: "length"`. Its docs recommend 16,000 or more, or omitting the field. A cap
/// below that is raised to it; no cap stays no cap. (Input plus `max_tokens` must fit the 4M
/// window, which the trim budget guarantees: a request is trimmed to well under it.)
pub(crate) const SUBQ_MIN_OUTPUT_TOKENS: u32 = 16_000;

pub(super) fn subq_output_floor(model: &str, cap: Option<u32>) -> Option<u32> {
    if model.starts_with("subq::") {
        cap.map(|c| c.max(SUBQ_MIN_OUTPUT_TOKENS))
    } else {
        cap
    }
}
