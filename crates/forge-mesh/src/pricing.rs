//! Per-model pricing and cost computation (FR-5, A-7). Rates are bundled defaults and
//! user-overridable via config, so a provider price change needs no release.

use std::collections::HashMap;

/// USD price per 1,000 tokens for a model's input and output. `cache_read_per_1k` is the discounted
/// rate for prompt tokens served from the provider's cache; `None` means we have no cache rate, so
/// cached tokens fall back to the full input rate (no discount assumed).
#[derive(Debug, Clone, Copy)]
pub struct ModelRate {
    pub input_per_1k: f64,
    pub output_per_1k: f64,
    pub cache_read_per_1k: Option<f64>,
}

impl From<forge_config::PriceOverride> for ModelRate {
    fn from(o: forge_config::PriceOverride) -> Self {
        ModelRate {
            input_per_1k: o.input_per_1k,
            output_per_1k: o.output_per_1k,
            cache_read_per_1k: o.cache_read_per_1k,
        }
    }
}

/// A table of model id -> rate. Unknown models cost nothing (e.g. local Ollama).
#[derive(Debug, Clone)]
pub struct Pricing {
    rates: HashMap<String, ModelRate>,
}

/// Bundled default rates (USD per 1k tokens) for the models Forge ships in its defaults,
/// approximating mid-2026 list prices. Overridable via config (A-7).
/// Documented in docs/features/mesh-routing.md. INVARIANT: any METERED model added to the
/// catalog defaults MUST get an entry here (or a fetched/config price) — an absent entry prices
/// as $0.0 and cost-tiered routing then treats the most expensive model as the cheapest.
const DEFAULT_RATES: &[(&str, f64, f64)] = &[
    ("openai::gpt-4o-mini", 0.00015, 0.0006),
    // GPT-5.6 line. OpenRouter does not list any `openai/gpt-5.6*` model, so the fetched layer
    // never had a row for these and cost_for() returned $0 for every codex-cli / codex-oauth
    // decision — the only cost signal left was `capability::known_burn_weight`'s hardcoded
    // ladder, which still described the pre-discount prices. These rows are the bundled fallback;
    // the models.dev fetch (`context_windows::models_dev_pricing`) refreshes them live. USD per
    // 1k tokens; verified against models.dev `api.json` (openai provider, release 2026-07-09)
    // and OpenCode Go's published table, 2026-09-02. The CLI bridges bill the same model.
    ("openai::gpt-5.6-luna", 0.0002, 0.0012),
    ("openai::gpt-5.6-terra", 0.002, 0.012),
    ("openai::gpt-5.6-sol", 0.004, 0.020),
    ("openai::gpt-5.6", 0.004, 0.020),
    ("codex-cli::gpt-5.6-luna", 0.0002, 0.0012),
    ("codex-cli::gpt-5.6-terra", 0.002, 0.012),
    ("codex-cli::gpt-5.6-sol", 0.004, 0.020),
    ("codex-cli::gpt-5.6", 0.004, 0.020),
    ("codex-oauth::gpt-5.6-luna", 0.0002, 0.0012),
    ("codex-oauth::gpt-5.6-terra", 0.002, 0.012),
    ("codex-oauth::gpt-5.6-sol", 0.004, 0.020),
    ("codex-oauth::gpt-5.6", 0.004, 0.020),
    // Opus 4.8's actual list price is $5/$25 per 1M tokens (0.005/0.025 per 1k). The prior entry
    // here (0.015/0.075, i.e. $15/$75) was a copied Opus 4.1 rate (4.1 genuinely is $15/$75) — ~3x
    // too high for 4.8 — and inflated its estimated_cost enough to distort cost-tiered routing
    // comparisons against other frontier models.
    ("anthropic::claude-opus-4-8", 0.005, 0.025),
    // Claude Fable 5 / Mythos 5 are $10/$50 per 1M (0.010/0.050 per 1k) — the fleet's priciest
    // models. Without an entry they price as $0 (unknown = free), so cost-tiered routing would
    // treat the most expensive metered models as the cheapest. Verified against Anthropic's
    // pricing page (platform.claude.com/docs/en/about-claude/pricing), 2026-07-10.
    ("anthropic::claude-fable-5", 0.010, 0.050),
    ("anthropic::claude-mythos-5", 0.010, 0.050),
    // The rest of the current Claude line, which auto-discovery surfaces the moment an Anthropic
    // key is present: Opus 5 (released 2026-07-24) lists at the same $5/$25 per 1M as Opus 4.8,
    // Sonnet 5 at $3/$15, Haiku 4.5 at $1/$5. None had an entry, so all three priced as $0 and
    // the cost axis ranked the fleet's frontier model as its cheapest. Nothing else can fill the
    // gap: Anthropic's `/v1/models` reports context windows but no prices, and the fetched layer
    // only ever yields `openrouter::…` ids — these bundled rows are the ONLY price these native
    // ids get. Sonnet 5's $2/$10 introductory rate runs through 2026-08-31; the steady-state
    // $3/$15 is encoded deliberately (the same call `capability::known_burn_weight` made for its
    // 3.0 weight) so the constant doesn't silently go stale the day the intro price expires.
    // Verified against Anthropic's pricing page
    // (platform.claude.com/docs/en/about-claude/pricing), 2026-07-25.
    ("anthropic::claude-opus-5", 0.005, 0.025),
    ("anthropic::claude-sonnet-5", 0.003, 0.015),
    ("anthropic::claude-haiku-4-5", 0.001, 0.005),
    // Additional BYOK providers (approx mid-2026 list prices, USD per 1k tokens).
    // Override via config [mesh.pricing] if a price changes (A-7).
    ("gemini::gemini-2.5-flash", 0.0003, 0.0025),
    ("gemini::gemini-2.5-pro", 0.00125, 0.01),
    ("deepseek::deepseek-chat", 0.00027, 0.0011),
    ("xai::grok-4", 0.003, 0.015),
    // SubQ Snap: $0.04 per 1M text input (images $0.08, not modelled), output free, no cached-input
    // price published, so cached tokens bill at the input rate (docs.subq.ai/using-the-api/models,
    // 2026-12-05). `subq-snap-latest` is an alias of 1.3.
    ("subq::subq-snap-1.3", 0.00004, 0.0),
    ("subq::subq-snap-latest", 0.00004, 0.0),
    // Local models (ollama::*) and gateway/per-model providers (open_router::*, where the
    // effective price depends on the routed model) are intentionally absent -> free unless
    // priced via config. cost_for() returns 0.0 for any unlisted model (never panics).
];

/// Bundled rates for models whose provider publishes a cached-input price too (USD per 1k tokens:
/// input, output, cached input).
///
/// SubQ Savant: $0.10 / $0.50 per 1M, cached input $0.01 per 1M, flat at every context length
/// (docs.subq.ai, 2026-12-02). `subq-savant-latest` is an alias of the same model.
const DEFAULT_CACHED_RATES: &[(&str, f64, f64, f64)] = &[
    ("subq::subq-savant-1.4", 0.0001, 0.0005, 0.00001),
    ("subq::subq-savant-latest", 0.0001, 0.0005, 0.00001),
];

impl Default for Pricing {
    fn default() -> Self {
        let mut rates: HashMap<String, ModelRate> = DEFAULT_RATES
            .iter()
            .map(|&(id, input_per_1k, output_per_1k)| {
                (
                    id.to_string(),
                    ModelRate {
                        input_per_1k,
                        output_per_1k,
                        cache_read_per_1k: None,
                    },
                )
            })
            .collect();
        rates.extend(DEFAULT_CACHED_RATES.iter().map(|&(id, i, o, c)| {
            (
                id.to_string(),
                ModelRate {
                    input_per_1k: i,
                    output_per_1k: o,
                    cache_read_per_1k: Some(c),
                },
            )
        }));
        Self { rates }
    }
}

impl Pricing {
    /// Build from explicit rates (used by config overrides and tests).
    pub fn from_rates(rates: HashMap<String, ModelRate>) -> Self {
        Self { rates }
    }

    /// Apply user overrides on top of the defaults (overrides win per model id).
    pub fn with_overrides(mut self, overrides: HashMap<String, ModelRate>) -> Self {
        self.rates.extend(overrides);
        self
    }

    /// Bundled defaults with the config's per-model overrides applied (A-7).
    pub fn from_config(config: &forge_config::Config) -> Self {
        let overrides = config
            .mesh
            .pricing
            .iter()
            .map(|(id, &o)| (id.clone(), o.into()))
            .collect();
        Pricing::default().with_overrides(overrides)
    }

    /// Bundled defaults, then prices fetched from a provider's model API (e.g. OpenRouter),
    /// then the config's explicit overrides — so precedence is defaults < fetched < user config.
    /// This is what lets gateway/credit spend be tracked: those models aren't in the bundled
    /// defaults, so without the fetched layer their cost is $0 and the budget cap can't see it.
    pub fn from_config_with_fetched(
        config: &forge_config::Config,
        fetched: impl IntoIterator<Item = (String, f64, f64, Option<f64>)>,
    ) -> Self {
        let fetched_rates = fetched
            .into_iter()
            .map(|(id, input_per_1k, output_per_1k, cache_read_per_1k)| {
                (
                    id,
                    ModelRate {
                        input_per_1k,
                        output_per_1k,
                        cache_read_per_1k,
                    },
                )
            })
            .collect();
        let config_overrides = config
            .mesh
            .pricing
            .iter()
            .map(|(id, &o)| (id.clone(), o.into()))
            .collect();
        Pricing::default()
            .with_overrides(fetched_rates)
            .with_overrides(config_overrides)
    }

    /// Compute the USD cost of a call given token counts. Unknown models cost nothing. Charges all
    /// input at the full rate — use [`cost_for_usage`](Self::cost_for_usage) when cache-read counts
    /// are known so cached tokens get their discounted rate.
    /// Documented in docs/features/mesh-routing.md.
    pub fn cost_for(&self, model: &str, input_tokens: u64, output_tokens: u64) -> f64 {
        match self.rates.get(model) {
            Some(rate) => {
                (input_tokens as f64 / 1000.0) * rate.input_per_1k
                    + (output_tokens as f64 / 1000.0) * rate.output_per_1k
            }
            None => 0.0,
        }
    }

    /// Compute the USD cost of a call from its [`Usage`], pricing cache-read tokens at the model's
    /// discounted cache rate (the provider bills them well below the full input rate). Fresh input
    /// = `input_tokens - cached_input_tokens`. With no cache rate or no cached tokens this equals
    /// [`cost_for`](Self::cost_for). Unknown models cost nothing.
    /// Documented in docs/features/mesh-routing.md.
    ///
    /// When the provider does not report cache hits at all, no discount is claimed and the whole
    /// input is priced fresh. That makes the result a conservative UPPER bound for such providers
    /// rather than a measurement — the one safe direction to err, since inventing a cache hit rate
    /// would under-bill a real budget.
    ///
    /// A cost the provider REPORTED for the call ([`forge_types::Usage::reported_cost_usd`]) wins
    /// over the estimate for a metered model: a gateway that spreads one id across upstreams at
    /// different prices bills whichever served the request, which no rate table can know. A
    /// subscription model never takes it — a plan bills nothing per request, and recording the
    /// notional figure would spend the user's real budget on a flat-rate turn.
    pub fn cost_for_usage(&self, model: &str, usage: &forge_types::Usage) -> f64 {
        if let Some(reported) = usage.reported_cost_usd {
            if !crate::catalog::is_subscription(model) {
                return reported;
            }
        }
        // Flat-rate ChatGPT plan: the bundled codex rows exist so ROUTING can rank these models
        // (`estimated_cost`), not to bill a per-token figure the plan never charges.
        if model.starts_with("codex-cli::") || model.starts_with("codex-oauth::") {
            return 0.0;
        }
        let Some(rate) = self.rates.get(model) else {
            return 0.0;
        };
        let cached = usage.cached_input_tokens_or_zero().min(usage.input_tokens);
        let fresh = usage.input_tokens - cached;
        let cache_rate = rate.cache_read_per_1k.unwrap_or(rate.input_per_1k);
        (fresh as f64 / 1000.0) * rate.input_per_1k
            + (cached as f64 / 1000.0) * cache_rate
            + (usage.output_tokens as f64 / 1000.0) * rate.output_per_1k
    }

    /// A *relative* cost comparator for routing: the price of a nominal turn (1000 in / 500
    /// out). Not a forecast — only used to rank candidate models against each other. Unpriced
    /// models (local, gateways) compare as 0.0 (cheapest).
    /// Documented in docs/features/mesh-routing.md.
    pub fn estimated_cost(&self, model: &str) -> f64 {
        self.cost_for(model, NOMINAL_INPUT_TOKENS, NOMINAL_OUTPUT_TOKENS)
    }

    /// A LIST price for the model behind `model`, even when `model` itself is billed some other
    /// way. Falls back to any tracked rate for the same bare model name under a different
    /// namespace (e.g. `openrouter::moonshotai/kimi-k3` answers for `opencode_go::kimi-k3`).
    ///
    /// This exists for subscription surfaces, which correctly cost $0 through
    /// [`estimated_cost`](Self::estimated_cost) — nothing is billed per request — yet still spend a
    /// dollar-denominated plan allowance at wildly different rates per model. The marginal price is
    /// the only signal that separates them, and it must NOT be written back into the rate table:
    /// that would bill a subscription turn against the user's real budget. The lowest tracked rate
    /// wins when several namespaces list the same model, so the derived figure is conservative and
    /// deterministic. Returns `None` when nothing is tracked — never a fabricated zero.
    pub fn reference_estimated_cost(&self, model: &str) -> Option<f64> {
        if let Some(rate) = self.rates.get(model) {
            return Some(estimate(rate));
        }
        let bare = bare_model_name(model);
        self.rates
            .iter()
            .filter(|(id, _)| bare_model_name(id).eq_ignore_ascii_case(bare))
            .map(|(_, rate)| estimate(rate))
            .filter(|cost| *cost > 0.0)
            .min_by(f64::total_cmp)
    }

    /// What `usage` would cost at the LIST price of the model behind `model`: the same lookup as
    /// [`reference_estimated_cost`](Self::reference_estimated_cost) (exact id first, then the
    /// cheapest positive rate for the bare model name under any namespace), priced like
    /// [`cost_for_usage`](Self::cost_for_usage).
    ///
    /// The bench uses it to put subscription and free calls, which record $0, on the same axis as
    /// metered ones. The result is a NOTIONAL figure and must never be written back as spend.
    /// `None` when no positive rate is tracked for the model.
    pub fn reference_cost_for_usage(&self, model: &str, usage: &forge_types::Usage) -> Option<f64> {
        let priced = |rate: &ModelRate| {
            let cached = usage.cached_input_tokens_or_zero().min(usage.input_tokens);
            let fresh = usage.input_tokens - cached;
            let cache_rate = rate.cache_read_per_1k.unwrap_or(rate.input_per_1k);
            (fresh as f64 / 1000.0) * rate.input_per_1k
                + (cached as f64 / 1000.0) * cache_rate
                + (usage.output_tokens as f64 / 1000.0) * rate.output_per_1k
        };
        let positive = |rate: &&ModelRate| rate.input_per_1k > 0.0 || rate.output_per_1k > 0.0;
        if let Some(rate) = self.rates.get(model).filter(positive) {
            return Some(priced(rate));
        }
        let bare = bare_model_name(model);
        self.rates
            .iter()
            .filter(|(id, _)| bare_model_name(id).eq_ignore_ascii_case(bare))
            .map(|(_, rate)| rate)
            .filter(positive)
            .map(priced)
            .min_by(f64::total_cmp)
    }

    /// Whether we hold a rate for `model` that is EXPLICITLY zero on both input and output.
    ///
    /// This is the difference between "we know it is free" and "we have no idea what it costs",
    /// which [`cost_for`](Self::cost_for) flattens to the same `0.0`. Reading that flattened zero
    /// as free is the billing bug [`crate::catalog::is_free`] guards against, so a caller judging
    /// an unsuffixed gateway model must ask THIS instead: an absent rate answers `false`, exactly
    /// as a conservative classifier should.
    pub fn is_explicitly_free(&self, model: &str) -> bool {
        self.rates.get(model).is_some_and(|rate| {
            rate.input_per_1k <= f64::EPSILON && rate.output_per_1k <= f64::EPSILON
        })
    }
}

/// The vendor-independent model name inside an id: everything after `provider::`, then after the
/// last `/` of a vendor-scoped gateway path. `opencode_go::kimi-k3` and
/// `openrouter::moonshotai/kimi-k3` both reduce to `kimi-k3`.
fn bare_model_name(id: &str) -> &str {
    id.split_once("::")
        .map_or(id, |(_, model)| model)
        .rsplit('/')
        .next()
        .unwrap_or(id)
}

/// The window to assume for `id` when nothing is stored for that exact id, inferred from a window
/// stored for the SAME model under another namespace: `opencode::muse-spark-1.3-contributor-free`
/// borrows what OpenRouter published for `openrouter::meta/muse-spark-1.3-contributor`.
///
/// Gateways (OpenCode Zen and Go, and any custom OpenAI-compatible endpoint) publish no window in
/// their model lists, so without this every model behind one falls to
/// [`CONSERVATIVE_CONTEXT_WINDOW`] — and a 32k assumption on a million-token model makes long turns
/// trim themselves for no reason. The lowest matching window wins, because a gateway may serve the
/// model with a smaller window than its native vendor does and under-assuming only costs context.
/// The `-free` suffix Forge appends to a gateway's free tier is not part of the model's name.
/// Documented in docs/features/mesh-routing.md.
pub fn cross_namespace_window(id: &str, windows: &HashMap<String, u32>) -> Option<u32> {
    let want = normalized_bare_name(id);
    if want.is_empty() {
        return None;
    }
    windows
        .iter()
        .filter(|(other, _)| *other != id && normalized_bare_name(other) == want)
        .map(|(_, window)| *window)
        .filter(|window| *window > 0)
        .min()
}

/// A model id reduced to the vendor-independent name used to match the same model across
/// namespaces: the part after `provider::`, then after the last `/`, minus Forge's `-free` tier
/// suffix and a trailing quantization tag, lowercased, with a dash between two digits read as a
/// version dot. Gateway aliases spell one model many ways: InferHub's `combo/glm-5-3-flash-fp` is
/// `glm-5.3-flash`, and without this it matched nothing and fell to the 32k floor.
fn normalized_bare_name(id: &str) -> String {
    let bare = bedrock_model_name(id).unwrap_or_else(|| bare_model_name(id));
    let mut name = bare.strip_suffix("-free").unwrap_or(bare).to_lowercase();
    const QUANT_TAGS: &[&str] = &[
        "-fp", "-fp4", "-fp8", "-fp16", "-bf16", "-int4", "-int8", "-awq", "-gptq",
    ];
    if let Some(tag) = QUANT_TAGS.iter().find(|tag| name.ends_with(*tag)) {
        name.truncate(name.len() - tag.len());
    }
    let chars: Vec<char> = name.chars().collect();
    chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let between_digits = c == '-'
                && i > 0
                && chars[i - 1].is_ascii_digit()
                && chars.get(i + 1).is_some_and(char::is_ascii_digit);
            if between_digits {
                '.'
            } else {
                c
            }
        })
        .collect()
}

/// A Bedrock id names the vendor, and for an inference profile the routing geography, ahead of the
/// model: `global.moonshotai.kimi-k3`. Without stripping both it matched nothing published
/// elsewhere, and a million-token model was trimmed to the 32k conservative floor.
fn bedrock_model_name(id: &str) -> Option<&str> {
    const GEOGRAPHIES: &[&str] = &[
        "global.", "us-gov.", "us.", "eu.", "apac.", "jp.", "au.", "ca.",
    ];
    let model = id.strip_prefix("bedrock::")?;
    let model = GEOGRAPHIES
        .iter()
        .find_map(|geography| model.strip_prefix(geography))
        .unwrap_or(model);
    Some(model.split_once('.').map_or(model, |(_, name)| name))
}

fn estimate(rate: &ModelRate) -> f64 {
    (NOMINAL_INPUT_TOKENS as f64 / 1000.0) * rate.input_per_1k
        + (NOMINAL_OUTPUT_TOKENS as f64 / 1000.0) * rate.output_per_1k
}

/// Nominal token mix used only to rank candidate models by relative cost.
/// Documented in docs/features/mesh-routing.md; value asserted in sync by `doc_sync::mesh_routing_doc_matches_live_constants`.
pub(crate) const NOMINAL_INPUT_TOKENS: u64 = 1000;
pub(crate) const NOMINAL_OUTPUT_TOKENS: u64 = 500;

/// A conservative context window (tokens) assumed for a model we have NO better figure for —
/// neither a fetched window (provider API) nor a hardcoded bridge value in [`context_limit`]. 32k
/// is the common floor for modern chat models, so trimming a transcript to this rarely overflows an
/// unknown model while still letting a real turn through. Used by the core to bound what it sends.
pub const CONSERVATIVE_CONTEXT_WINDOW: u32 = 32_000;

/// SubQ Savant's documented context window (input + `max_tokens`).
pub const SUBQ_SAVANT_CONTEXT_WINDOW: u32 = 4_000_000;

/// SubQ Snap's documented context window ("384K tokens"; read as 384,000, the lower reading).
pub const SUBQ_SNAP_CONTEXT_WINDOW: u32 = 384_000;

/// A provider-independent context window that Forge knows authoritatively and should prefer over
/// missing or stale discovery metadata. Keep this deliberately narrow: most API models belong in
/// the fetched `model_context` cache, while entries here cover documented models whose compatible
/// `/models` endpoint omits the field (or a third-party catalog reports a provisional floor).
pub fn authoritative_context_limit(model: &str) -> Option<u32> {
    let model_id = model
        .split_once("::")
        .map_or(model, |(_, model_id)| model_id)
        .rsplit('/')
        .next()
        .unwrap_or(model);
    if model_id.eq_ignore_ascii_case("qwen3.7-max")
        || model_id.eq_ignore_ascii_case("qwen3.8-max-preview")
    {
        Some(1_000_000)
    } else if model.starts_with("subq::") && model_id.to_lowercase().starts_with("subq-savant") {
        // SubQ's `/v1/models` carries no `context_length`; the documented window is 4M tokens,
        // shared by input and `max_tokens`.
        Some(SUBQ_SAVANT_CONTEXT_WINDOW)
    } else if model.starts_with("subq::")
        && matches!(
            model_id.to_lowercase().as_str(),
            "subq-snap-1.3" | "subq-snap-latest"
        )
    {
        Some(SUBQ_SNAP_CONTEXT_WINDOW)
    } else {
        None
    }
}

/// The context-window size (in tokens) for a model id, or `None` when we don't have a
/// well-established figure. Only used as a last-resort fallback for subscription CLI and OAuth
/// bridges whose model lists can't be queried via an API; all other models should have their windows fetched from
/// the provider's model endpoint and persisted via `context_windows::fetch_and_persist`. Returns
/// `None` for non-bridge models so the statusline omits a fabricated denominator; the core falls
/// back to
/// [`CONSERVATIVE_CONTEXT_WINDOW`] only when it must actually bound a request.
/// Documented in docs/features/mesh-routing.md.
pub fn context_limit(model: &str) -> Option<u32> {
    // Subscription bridges carry no queryable API — their windows are hardcoded here.
    // Codex OAuth names the same Codex family as the CLI bridge, including the 5.6 aliases
    // and gpt-5.3-codex, so it uses the documented 272k family window as well.
    // All other providers must have their windows fetched from the provider's model endpoint
    // and persisted via `context_windows::fetch_and_persist`; `None` here tells the core to
    // use the DB-stored fetched value or fall back to `CONSERVATIVE_CONTEXT_WINDOW`.
    let (provider, bridge_model) = model.split_once("::").unwrap_or((model, ""));
    match provider {
        // Opus (4.6+) and Sonnet (4.5+) both GA'd to a 1M-token context window in March 2026 —
        // Haiku has not. A flat per-provider figure silently under-assumed the real window once
        // it grew past 200k.
        "claude-cli" if bridge_model.contains("haiku") => Some(200_000),
        "claude-cli" => Some(1_000_000),
        "codex-cli" | "codex-oauth" => Some(272_000),
        "agy-cli" => Some(1_000_000),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_gateway_model_borrows_the_window_published_for_the_same_model_elsewhere() {
        use std::collections::HashMap;
        let mut windows = HashMap::new();
        windows.insert(
            "openrouter::meta/muse-spark-1.3-contributor".to_string(),
            1_048_576_u32,
        );
        assert_eq!(
            super::cross_namespace_window("opencode::muse-spark-1.3-contributor-free", &windows),
            Some(1_048_576)
        );
    }

    #[test]
    fn a_bedrock_inference_profile_borrows_the_window_of_the_same_model() {
        // `global.moonshotai.kimi-k3` is how Bedrock invokes Kimi K3; the store holds 1,048,576
        // for it under every other namespace, and the bare Bedrock id used to match none of them.
        use std::collections::HashMap;
        let mut windows = HashMap::new();
        windows.insert("openrouter::moonshotai/kimi-k3".to_string(), 1_048_576_u32);
        windows.insert("openrouter::moonshotai/kimi-k2.5".to_string(), 262_144_u32);
        for id in [
            "bedrock::global.moonshotai.kimi-k3",
            "bedrock::us.moonshotai.kimi-k3",
            "bedrock::moonshotai.kimi-k3",
        ] {
            assert_eq!(
                super::cross_namespace_window(id, &windows),
                Some(1_048_576),
                "{id}"
            );
        }
        assert_eq!(
            super::cross_namespace_window("bedrock::moonshotai.kimi-k2.5", &windows),
            Some(262_144),
            "a dotted version must survive the vendor strip"
        );
        assert_eq!(
            super::cross_namespace_window("openai::gpt-5.6", &windows),
            None,
            "dots outside Bedrock ids are part of the model name"
        );
    }

    #[test]
    fn a_gateway_alias_with_dashed_version_and_quant_tag_borrows_the_window() {
        use std::collections::HashMap;
        let mut windows = HashMap::new();
        windows.insert("inferhub::glm-5.3-flash".to_string(), 1_000_000_u32);
        windows.insert("inferhub::glm-5.3-flashx".to_string(), 1_000_000_u32);
        windows.insert("openrouter::z-ai/glm-5.2".to_string(), 200_000_u32);
        assert_eq!(
            super::cross_namespace_window("inferhub::combo/glm-5-3-flash-fp", &windows),
            Some(1_000_000)
        );
        assert_eq!(
            super::cross_namespace_window("inferhub::combo/glm-5-3-flash-fp8", &windows),
            Some(1_000_000)
        );
        assert_eq!(
            super::cross_namespace_window("inferhub::combo/glm-5-1-flash-fp", &windows),
            None,
            "a different version never matches"
        );
    }

    #[test]
    fn the_lowest_published_window_wins_and_a_different_model_never_matches() {
        use std::collections::HashMap;
        let mut windows = HashMap::new();
        windows.insert("openrouter::meta/muse-spark-1.3".to_string(), 1_048_576_u32);
        windows.insert("somegateway::muse-spark-1.3".to_string(), 262_144_u32);
        windows.insert("openrouter::meta/muse-spark-1.2".to_string(), 999_u32);
        assert_eq!(
            super::cross_namespace_window("opencode::muse-spark-1.3-free", &windows),
            Some(262_144),
            "a gateway may serve a smaller window than the native vendor"
        );
        assert_eq!(
            super::cross_namespace_window("opencode::kimi-k3-free", &windows),
            None
        );
    }

    #[test]
    fn explicit_zero_is_distinguished_from_an_absent_rate() {
        use std::collections::HashMap;
        let mut rates = HashMap::new();
        rates.insert(
            "openrouter::stealth/ox-alpha".to_string(),
            super::ModelRate {
                input_per_1k: 0.0,
                output_per_1k: 0.0,
                cache_read_per_1k: None,
            },
        );
        let pricing = super::Pricing::from_rates(rates);
        assert!(pricing.is_explicitly_free("openrouter::stealth/ox-alpha"));
        // Both cost $0 for routing, but only one is EVIDENCE of being free.
        assert_eq!(pricing.estimated_cost("openrouter::never-heard-of-it"), 0.0);
        assert!(!pricing.is_explicitly_free("openrouter::never-heard-of-it"));
    }

    use super::*;

    #[test]
    fn cost_is_tokens_times_rate_per_1k() {
        let mut rates = HashMap::new();
        rates.insert(
            "openai::gpt-4o-mini".to_string(),
            ModelRate {
                input_per_1k: 0.00015,
                output_per_1k: 0.0006,
                cache_read_per_1k: None,
            },
        );
        let pricing = Pricing { rates };

        // 1000 input @ 0.00015 + 2000 output @ 0.0006 = 0.00015 + 0.0012 = 0.00135
        let cost = pricing.cost_for("openai::gpt-4o-mini", 1000, 2000);
        assert!((cost - 0.00135).abs() < 1e-9, "got {cost}");
    }

    #[test]
    fn unknown_model_is_free() {
        let pricing = Pricing::default();
        assert_eq!(pricing.cost_for("ollama::llama3.2", 5000, 5000), 0.0);
    }

    #[test]
    fn context_limit_covers_subscription_bridges() {
        // CLI bridges can't be queried via API — windows are hardcoded here only.
        // Opus and Sonnet both GA'd to 1M context in March 2026; Haiku did not.
        assert_eq!(context_limit("claude-cli::opus"), Some(1_000_000));
        assert_eq!(context_limit("claude-cli::sonnet"), Some(1_000_000));
        assert_eq!(context_limit("claude-cli::haiku"), Some(200_000));
        assert_eq!(context_limit("claude-cli::"), Some(1_000_000));
        assert_eq!(context_limit("codex-cli::"), Some(272_000));
        assert_eq!(context_limit("codex-cli::gpt-5.5"), Some(272_000));
        assert_eq!(context_limit("codex-oauth::gpt-5.6-terra"), Some(272_000));
        assert_eq!(context_limit("codex-oauth::gpt-5.6-sol"), Some(272_000));
        assert_eq!(context_limit("codex-oauth::gpt-5.6-luna"), Some(272_000));
        assert_eq!(context_limit("codex-oauth::gpt-5.3-codex"), Some(272_000));
        assert_eq!(context_limit("agy-cli::"), Some(1_000_000));
        // All non-bridge models return None — their windows come from DB (fetch_and_persist).
        // That includes the newest Claude API ids: Anthropic's `/v1/models` reports
        // `context_window` per model, so hardcoding a figure here would only shadow live data.
        assert_eq!(context_limit("anthropic::claude-opus-5"), None);
        assert_eq!(context_limit("anthropic::claude-opus-4-8"), None);
        assert_eq!(context_limit("gemini::gemini-2.5-pro"), None);
        assert_eq!(context_limit("openai::gpt-4o"), None);
        assert_eq!(context_limit("openrouter::qwen/qwen3-coder:free"), None);
        assert_eq!(context_limit("nvidia::meta/llama-3.1-405b-instruct"), None);
        assert_eq!(context_limit("groq::llama-3.3-70b-versatile"), None);
        assert_eq!(context_limit("ollama::some-local-model"), None);
    }

    #[test]
    fn authoritative_context_limit_covers_qwen_max_upgrade_family() {
        for model in [
            "qwencloud::qwen3.7-max",
            "qwencloud::qwen3.8-max-preview",
            "openrouter::qwen/qwen3.8-max-preview",
        ] {
            assert_eq!(
                authoritative_context_limit(model),
                Some(1_000_000),
                "{model} should use Qwen Max's documented 1M context"
            );
        }
        assert_eq!(authoritative_context_limit("qwencloud::qwen3.7-plus"), None);
        assert_eq!(authoritative_context_limit("qwencloud::qwen3.6-max"), None);
    }

    #[test]
    fn subq_savant_has_a_four_million_window_and_published_prices() {
        for model in ["subq::subq-savant-1.4", "subq::subq-savant-latest"] {
            assert_eq!(
                authoritative_context_limit(model),
                Some(4_000_000),
                "{model}"
            );
        }
        assert_eq!(
            authoritative_context_limit("openrouter::subq/subq-savant-1.4"),
            None
        );
        let p = Pricing::default();
        let usage = forge_types::Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cached_input_tokens: Some(1_000_000),
            ..Default::default()
        };
        let cost = p.cost_for_usage("subq::subq-savant-1.4", &usage);
        assert!((cost - 0.51).abs() < 1e-9, "got {cost}");
        assert!((p.cost_for("subq::subq-savant-1.4", 1_000_000, 0) - 0.10).abs() < 1e-9);
        assert!((p.cost_for("subq::subq-savant-1.4", 0, 1_000_000) - 0.50).abs() < 1e-9);
    }

    #[test]
    fn subq_snap_has_its_documented_window_and_prices() {
        for model in ["subq::subq-snap-1.3", "subq::subq-snap-latest"] {
            assert_eq!(authoritative_context_limit(model), Some(384_000), "{model}");
        }
        assert_eq!(authoritative_context_limit("subq::subq-snap-1.2"), None);
        let p = Pricing::default();
        assert!((p.cost_for("subq::subq-snap-1.3", 1_000_000, 0) - 0.04).abs() < 1e-9);
        assert_eq!(p.cost_for("subq::subq-snap-1.3", 0, 1_000_000), 0.0);
    }

    #[test]
    fn defaults_price_the_paid_models() {
        let pricing = Pricing::default();
        assert!(pricing.cost_for("openai::gpt-4o-mini", 1000, 1000) > 0.0);
        assert!(pricing.cost_for("anthropic::claude-opus-4-8", 1000, 1000) > 0.0);
    }

    #[test]
    fn fable_and_mythos_are_priced_above_opus_not_free() {
        // The metered-path bug: with no DEFAULT_RATES entry, Fable/Mythos priced as $0 (unknown =
        // free), so cost-tiered routing treated the fleet's most expensive models as the cheapest.
        let p = Pricing::default();
        let opus = p.cost_for("anthropic::claude-opus-4-8", 1000, 1000);
        let fable = p.cost_for("anthropic::claude-fable-5", 1000, 1000);
        let mythos = p.cost_for("anthropic::claude-mythos-5", 1000, 1000);
        assert!(fable > 0.0 && mythos > 0.0, "must not price as free");
        assert!(
            fable > opus,
            "fable ({fable}) must be pricier than opus ({opus})"
        );
        assert!(
            (fable - mythos).abs() < 1e-12,
            "fable and mythos price equally"
        );
        // 1000 in @ 0.010/1k + 1000 out @ 0.050/1k = 0.010 + 0.050 = 0.060.
        assert!((fable - 0.060).abs() < 1e-9, "got {fable}");
    }

    #[test]
    fn current_claude_line_is_priced_not_free_and_ordered_by_tier() {
        // Same invariant Fable/Mythos hit: an absent DEFAULT_RATES row prices a metered model at
        // $0, and cost-tiered routing then reads the frontier model as the cheapest candidate.
        // Anthropic publishes no prices on `/v1/models` and the fetched layer only yields
        // `openrouter::…` ids, so these three native ids have no other source of truth.
        let p = Pricing::default();
        let opus_5 = p.estimated_cost("anthropic::claude-opus-5");
        let opus_4_8 = p.estimated_cost("anthropic::claude-opus-4-8");
        let sonnet_5 = p.estimated_cost("anthropic::claude-sonnet-5");
        let haiku_4_5 = p.estimated_cost("anthropic::claude-haiku-4-5");
        for (id, cost) in [
            ("claude-opus-5", opus_5),
            ("claude-sonnet-5", sonnet_5),
            ("claude-haiku-4-5", haiku_4_5),
        ] {
            assert!(cost > 0.0, "{id} must not price as free");
        }
        assert!(
            (opus_5 - opus_4_8).abs() < 1e-12,
            "Opus 5 lists at Opus 4.8's $5/$25 per 1M"
        );
        assert!(opus_5 > sonnet_5 && sonnet_5 > haiku_4_5, "tier ordering");
        // 1000 in @ 0.005/1k + 500 out @ 0.025/1k = 0.005 + 0.0125 = 0.0175.
        assert!((opus_5 - 0.0175).abs() < 1e-9, "got {opus_5}");
        // Sonnet 5 carries its steady-state $3/$15, not the introductory $2/$10 that lapses
        // 2026-08-31: 1000 in @ 0.003/1k + 500 out @ 0.015/1k = 0.003 + 0.0075 = 0.0105.
        assert!((sonnet_5 - 0.0105).abs() < 1e-9, "got {sonnet_5}");
        // 1000 in @ 0.001/1k + 500 out @ 0.005/1k = 0.001 + 0.0025 = 0.0035.
        assert!((haiku_4_5 - 0.0035).abs() < 1e-9, "got {haiku_4_5}");
    }

    #[test]
    fn defaults_price_the_new_byok_providers() {
        let p = Pricing::default();
        assert!(p.cost_for("gemini::gemini-2.5-flash", 1000, 1000) > 0.0);
        assert!(p.cost_for("gemini::gemini-2.5-pro", 1000, 1000) > 0.0);
        assert!(p.cost_for("deepseek::deepseek-chat", 1000, 1000) > 0.0);
        assert!(p.cost_for("xai::grok-4", 1000, 1000) > 0.0);
    }

    #[test]
    fn unpriced_openrouter_model_is_free_not_a_panic() {
        // Gateway models aren't bundled; cost falls back to 0.0 rather than panicking.
        let p = Pricing::default();
        assert_eq!(
            p.cost_for("open_router::deepseek/deepseek-chat", 9999, 9999),
            0.0
        );
    }

    #[test]
    fn fetched_prices_track_otherwise_unpriced_models_config_still_wins() {
        let mut config = forge_config::Config::default();
        // User pins an explicit price for one model.
        config.mesh.pricing.insert(
            "openrouter::vendor/a".to_string(),
            forge_config::PriceOverride {
                input_per_1k: 9.0,
                output_per_1k: 9.0,
                cache_read_per_1k: None,
            },
        );
        let fetched = vec![
            // Same model the user overrode — config must win.
            ("openrouter::vendor/a".to_string(), 1.0, 1.0, None),
            // A model with no bundled default and no config — fetched gives it a real price.
            ("openrouter::vendor/b".to_string(), 0.5, 2.0, Some(0.05)),
        ];
        let pricing = Pricing::from_config_with_fetched(&config, fetched);
        // vendor/a: config (9.0/9.0) wins over fetched (1.0/1.0).
        assert!((pricing.cost_for("openrouter::vendor/a", 1000, 1000) - 18.0).abs() < 1e-9);
        // vendor/b: previously $0 (unpriced), now tracked from the fetched rate.
        assert!((pricing.cost_for("openrouter::vendor/b", 1000, 1000) - 2.5).abs() < 1e-9);
    }

    #[test]
    fn a_reported_cost_is_recorded_for_metered_models_but_never_for_a_subscription() {
        // InferHub bills whichever upstream served the request and says so in `usage.cost`; the
        // rate table only holds the median ask.
        let fetched = vec![
            ("inferhub::glm-5.3-flash".to_string(), 0.00003, 0.0001, None),
            ("kimi::k3".to_string(), 0.003, 0.015, None),
        ];
        let pricing = Pricing::from_config_with_fetched(&forge_config::Config::default(), fetched);
        let usage = forge_types::Usage {
            input_tokens: 1000,
            output_tokens: 1000,
            reported_cost_usd: Some(0.00042),
            ..Default::default()
        };
        assert_eq!(
            pricing.cost_for_usage("inferhub::glm-5.3-flash", &usage),
            0.00042
        );
        assert_eq!(
            pricing.cost_for_usage("inferhub::never-priced", &usage),
            0.00042,
            "a reported charge is real spend even with no rate on file"
        );
        assert!(
            (pricing.cost_for_usage("kimi::k3", &usage) - 0.018).abs() < 1e-12,
            "a subscription ignores the reported figure and keeps its own table handling"
        );
        let unreported = forge_types::Usage {
            reported_cost_usd: None,
            ..usage
        };
        assert!(
            (pricing.cost_for_usage("inferhub::glm-5.3-flash", &unreported) - 0.00013).abs()
                < 1e-12
        );
    }

    #[test]
    fn cost_for_usage_prices_cached_tokens_at_the_discounted_rate() {
        let fetched = vec![("openrouter::m".to_string(), 1.0, 2.0, Some(0.1))];
        let pricing = Pricing::from_config_with_fetched(&forge_config::Config::default(), fetched);
        // 1000 input of which 800 cached, 500 output.
        // fresh 200 @ 1.0/1k = 0.2; cached 800 @ 0.1/1k = 0.08; output 500 @ 2.0/1k = 1.0 → 1.28.
        let usage = forge_types::Usage {
            input_tokens: 1000,
            output_tokens: 500,
            cached_input_tokens: Some(800),
            cost_usd: 0.0,
            ..Default::default()
        };
        assert!((pricing.cost_for_usage("openrouter::m", &usage) - 1.28).abs() < 1e-9);
        // A provider that does not report caching earns no discount it never evidenced: the whole
        // input prices as fresh (1.0 + 1.0 = 2.0), an upper bound rather than an invented split.
        let unknown = forge_types::Usage {
            cached_input_tokens: None,
            ..usage
        };
        assert!((pricing.cost_for_usage("openrouter::m", &unknown) - 2.0).abs() < 1e-9);
        // Without a cache rate, cached tokens fall back to the full input rate (= cost_for).
        let fetched2 = vec![("openrouter::n".to_string(), 1.0, 2.0, None)];
        let pricing2 =
            Pricing::from_config_with_fetched(&forge_config::Config::default(), fetched2);
        let u2 = forge_types::Usage {
            input_tokens: 1000,
            output_tokens: 500,
            cached_input_tokens: Some(800),
            cost_usd: 0.0,
            ..Default::default()
        };
        assert!(
            (pricing2.cost_for_usage("openrouter::n", &u2)
                - pricing2.cost_for("openrouter::n", 1000, 500))
            .abs()
                < 1e-9
        );
    }

    #[test]
    fn config_overrides_win_over_defaults() {
        let mut config = forge_config::Config::default();
        config.mesh.pricing.insert(
            "openai::gpt-4o-mini".to_string(),
            forge_config::PriceOverride {
                input_per_1k: 1.0,
                output_per_1k: 2.0,
                cache_read_per_1k: None,
            },
        );
        let pricing = Pricing::from_config(&config);
        // 1000 in * 1.0/1k + 1000 out * 2.0/1k = 1.0 + 2.0 = 3.0
        assert!((pricing.cost_for("openai::gpt-4o-mini", 1000, 1000) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn reference_cost_prices_a_subscription_call_at_the_list_rate_of_the_same_model() {
        use super::*;
        let fetched = vec![(
            "openrouter::moonshotai/kimi-k3".to_string(),
            0.003,
            0.015,
            Some(0.0003),
        )];
        let pricing = Pricing::from_config_with_fetched(&forge_config::Config::default(), fetched);
        let usage = forge_types::Usage {
            input_tokens: 10_000,
            output_tokens: 1_000,
            cached_input_tokens: Some(8_000),
            ..Default::default()
        };
        assert_eq!(pricing.cost_for_usage("kimi::kimi-k3", &usage), 0.0);
        // 2000 fresh * 0.003/1k + 8000 cached * 0.0003/1k + 1000 out * 0.015/1k
        let notional = pricing
            .reference_cost_for_usage("kimi::kimi-k3", &usage)
            .expect("bare-name fallback finds the openrouter rate");
        assert!((notional - (0.006 + 0.0024 + 0.015)).abs() < 1e-9);
        assert_eq!(
            pricing.reference_cost_for_usage("ollama::qwen3", &usage),
            None,
            "an untracked model has no notional price, never a fabricated zero"
        );
    }

    #[test]
    fn codex_plan_turns_are_not_billed_in_usd_but_still_rank_by_price() {
        let pricing = Pricing::from_config(&forge_config::Config::default());
        let usage = forge_types::Usage {
            input_tokens: 10_000,
            output_tokens: 1_000,
            ..Default::default()
        };
        for id in ["codex-cli::gpt-5.6-sol", "codex-oauth::gpt-5.6-sol"] {
            assert_eq!(pricing.cost_for_usage(id, &usage), 0.0, "{id}");
            assert!(
                pricing.estimated_cost(id) > 0.0,
                "{id} must keep its routing rate"
            );
        }
    }
}
