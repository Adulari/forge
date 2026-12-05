//! Which reasoning rung each provider surface can actually be asked for, and which one Forge
//! really sent.
//!
//! A Forge `/effort` pin is a single five-rung ladder (low → medium → high → xhigh → white-hot),
//! but no two provider surfaces expose the same ladder, and several expose none at all. Passing a
//! pin straight through therefore produces one of three silent failures: the request is rejected,
//! the rung is ignored, or — most misleading — nothing is sent and the model quietly runs at the
//! provider's own default while Forge reports the pinned level.
//!
//! So resolution is explicit and its result is carried, not inferred: [`resolve`] returns both the
//! rung that will be requested and WHY, and every surface that renders effort reads the answer from
//! here rather than echoing the pin back at the user.
//!
//! The ladders below are recorded from each binary's own `--help` (checked 2026-09-05), never
//! guessed. A surface whose ladder is unknown is modelled as unknown, not assumed to be five rungs.

use crate::EffortLevel;

/// Why the requested rung is or is not the rung being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortReason {
    /// No pin is active, so Forge sends no effort field and the provider applies its own default.
    /// The rung the model then runs at is NOT knowable from here.
    ProviderDefault,
    /// The requested rung is supported and is what gets sent.
    AsRequested,
    /// The surface's ladder stops below the request, so the top rung it does have is sent.
    ClampedToCeiling,
    /// The surface offers no such rung but does offer higher ones, so the closest rung BELOW the
    /// request is sent. Only reachable on a ladder with a gap in it (Kimi Code: low/high/max).
    ClampedToOffered,
    /// The surface exposes no reasoning-effort control at all; the pin cannot reach the model and
    /// only affects Forge-side routing.
    NoControl,
}

/// The outcome of asking a provider surface for a rung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffortDecision {
    /// What the session asked for (`None` when nothing is pinned).
    pub requested: Option<EffortLevel>,
    /// What is actually put on the wire (`None` when nothing is sent).
    pub sent: Option<EffortLevel>,
    pub reason: EffortReason,
}

impl EffortDecision {
    /// Whether Forge itself determined the rung the model runs at. False whenever the model is
    /// running at a provider default — the case a status readout must not present as a known level.
    pub fn is_forge_set(self) -> bool {
        self.sent.is_some()
    }
}

/// Every rung, weakest first — the ladder a `/effort` pin is expressed in.
const FULL_LADDER: &[EffortLevel] = &[
    EffortLevel::Low,
    EffortLevel::Medium,
    EffortLevel::High,
    EffortLevel::XHigh,
    EffortLevel::WhiteHot,
];

/// Kimi Code's rungs. Its `/models` publishes `think_efforts.valid_efforts = ["low","high","max"]`
/// for every model that has the control (read 2026-09-14) — no `medium` and no `xhigh`. Those three
/// map onto Forge's Low / High / White-hot (whose wire spelling is `max`). Not a prefix of
/// `FULL_LADDER`, so it is its own list rather than a slice: sending `medium`/`xhigh` would name a
/// rung Kimi does not define.
const KIMI_LADDER: &[EffortLevel] = &[EffortLevel::Low, EffortLevel::High, EffortLevel::WhiteHot];

/// Per-model ladders a provider PUBLISHED at discovery, keyed by full Forge id, as a bitmask over
/// [`FULL_LADDER`]. A gateway such as InferHub lists `reasoning_levels` per model (`["low","high"]`
/// for GLM, `["max"]` for Kimi K3), and those beat the family guess below: sending `medium` to a
/// model that defines only low/high names a rung it does not have.
static DISCOVERED: std::sync::RwLock<Option<std::collections::HashMap<String, u8>>> =
    std::sync::RwLock::new(None);

/// Every subset of [`FULL_LADDER`], indexed by bitmask, so a discovered ladder can be handed out
/// as `&'static` like the built-in ones. 32 tiny slices, built once.
fn ladder_for_mask(mask: u8) -> &'static [EffortLevel] {
    static SUBSETS: std::sync::OnceLock<Vec<Vec<EffortLevel>>> = std::sync::OnceLock::new();
    SUBSETS.get_or_init(|| {
        (0u8..32)
            .map(|m| {
                FULL_LADDER
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| m & (1 << i) != 0)
                    .map(|(_, l)| *l)
                    .collect()
            })
            .collect()
    })[usize::from(mask & 31)]
    .as_slice()
}

/// A provider's published effort names → Forge rungs. `none`/`minimal` (reasoning off) have no
/// Forge pin and are dropped; `max` is white-hot's wire spelling.
pub fn levels_from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<EffortLevel> {
    let mut out: Vec<EffortLevel> = names.into_iter().filter_map(EffortLevel::parse).collect();
    out.sort_by_key(|l| FULL_LADDER.iter().position(|f| f == l));
    out.dedup();
    out
}

/// Record the ladders a provider published, replacing any earlier registration for those ids.
/// An empty list is ignored (no evidence), never registered as "no control".
pub fn register_discovered_ladders(entries: impl IntoIterator<Item = (String, Vec<EffortLevel>)>) {
    let mut guard = DISCOVERED.write().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(Default::default);
    for (id, levels) in entries {
        let mask = levels.iter().fold(0u8, |m, l| {
            m | FULL_LADDER
                .iter()
                .position(|f| f == l)
                .map_or(0, |i| 1 << i)
        });
        if mask != 0 {
            map.insert(id, mask);
        }
    }
}

fn discovered_ladder(provider: &str, model: &str) -> Option<&'static [EffortLevel]> {
    let guard = DISCOVERED.read().unwrap_or_else(|e| e.into_inner());
    let mask = *guard.as_ref()?.get(&format!("{provider}::{model}"))?;
    Some(ladder_for_mask(mask))
}

/// The rungs a provider surface accepts, weakest first. Empty means the surface has no control.
///
/// `provider` is the namespace of a Forge id (`codex-oauth::gpt-6-astra` → `codex-oauth`). A
/// ladder the provider published for this exact model ([`register_discovered_ladders`]) wins over
/// every rule below.
pub fn ladder(provider: &str, model: &str) -> &'static [EffortLevel] {
    if let Some(published) = discovered_ladder(provider, model) {
        return published;
    }
    match provider {
        // `claude --effort <level>` documents exactly Forge's five rungs: "(low, medium, high,
        // xhigh, max)". White-hot maps onto `max`.
        "claude-cli" => FULL_LADDER,
        // `agy --effort` documents "(low|medium|high)" and nothing above it.
        "agy-cli" => &FULL_LADDER[..3],
        // Codex takes a config override rather than a flag, and validates the value against the
        // model ("Supported reasoning efforts: …"). Its own models cache carries a
        // `supported_reasoning_efforts` field but ships it null, so there is no authoritative list
        // to read; xhigh is included because it is a value codex has accepted in this install's
        // own config. `max` is deliberately excluded — no evidence it is accepted, and being
        // clamped one rung down is recoverable where a rejected turn is not.
        "codex-cli" | "codex-oauth" => &FULL_LADDER[..4],
        // Kimi Code publishes `valid_efforts = ["low","high","max"]` — three rungs, not five (see
        // KIMI_LADDER). Keyed on the namespace because `k3` names no vendor family for the model
        // check below to find.
        "kimi" => KIMI_LADDER,
        // SubQ Savant documents low / high (default) / max, maps minimal→low, medium→high and
        // xhigh→max itself, and answers `none` with a 400 (reasoning cannot be switched off).
        // Offering only its three own rungs keeps `medium`/`xhigh` off the wire and means a pin
        // can never resolve to "off": a pin below the floor lands on `low`.
        "subq" => KIMI_LADDER,
        // Bedrock accepts `reasoning_effort` for its Moonshot models and ignores it: low, max and
        // a nonsense value produced byte-identical output lengths (22,517 tokens each, measured
        // 2026-09-23). Offering a rung there would be a control that does nothing.
        "bedrock" if model.to_lowercase().contains("moonshot") => &[],
        // DeepSeek V4 and Kimi define low/high/max; routes that publish no ladder answer `xhigh`
        // and `medium` with "reasoning_effort must be one of off (or none), low, high, or max",
        // so the generic ladder clamped a max pin to a rejected `xhigh`.
        _ if uses_low_high_max(provider, model) => KIMI_LADDER,
        // Everything else goes over the generic (genai/OpenAI-compatible) path, where an effort
        // field is only meaningful for a reasoning model.
        _ => {
            if model_has_reasoning_control(model) {
                &FULL_LADDER[..4]
            } else {
                &[]
            }
        }
    }
}

fn uses_low_high_max(provider: &str, model: &str) -> bool {
    let m = model.to_lowercase();
    provider == "deepseek" || m.contains("deepseek-v4") || m.contains("kimi")
}

/// Resolve a pin against what a provider surface can actually be asked for.
pub fn resolve(provider: &str, model: &str, requested: Option<EffortLevel>) -> EffortDecision {
    let rungs = ladder(provider, model);
    let Some(requested_level) = requested else {
        return EffortDecision {
            requested,
            sent: None,
            reason: EffortReason::ProviderDefault,
        };
    };
    let Some(&ceiling) = rungs.last() else {
        return EffortDecision {
            requested,
            sent: None,
            reason: EffortReason::NoControl,
        };
    };
    if rungs.contains(&requested_level) {
        return EffortDecision {
            requested,
            sent: Some(requested_level),
            reason: EffortReason::AsRequested,
        };
    }
    // The request names a rung this surface does not offer. Take the highest offered rung at or
    // BELOW it — never above.
    //
    // Clamping straight to the ceiling was right only while every ladder was a prefix of
    // `FULL_LADDER`, where "not offered" could only mean "above the top". A ladder with a hole in
    // it (Kimi Code: low/high/max, no medium or xhigh) broke that assumption badly: `medium`
    // jumped to the ceiling, so four of the five slider positions ran the model at its most
    // expensive rung. Rounding down keeps the pin monotonic and never escalates spend the user
    // did not ask for; for a prefix ladder it is identical to the old behaviour, because the only
    // unoffered rungs are the ones above the ceiling.
    let rank = |level: EffortLevel| FULL_LADDER.iter().position(|&l| l == level).unwrap_or(0);
    let wanted = rank(requested_level);
    let sent = rungs
        .iter()
        .rev()
        .copied()
        .find(|&rung| rank(rung) <= wanted)
        // Below the lowest rung the surface has: its floor is the closest it can get.
        .unwrap_or(rungs[0]);
    EffortDecision {
        requested,
        sent: Some(sent),
        reason: if sent == ceiling {
            EffortReason::ClampedToCeiling
        } else {
            EffortReason::ClampedToOffered
        },
    }
}

/// The argv that asks a CLI bridge for `level`.
///
/// Each binary spells the request differently — claude and agy take a `--effort` flag, codex has
/// no flag and takes a config override — so the spelling lives here beside the ladder rather than
/// in the bridge, where a new provider could quietly grow a fourth convention.
///
/// `provider` is a bridge namespace (`claude-cli`, `codex-cli`, `agy-cli`). Returns empty for a
/// surface with no CLI form.
pub fn bridge_args(provider: &str, level: EffortLevel) -> Vec<String> {
    let wire = wire_name(level);
    match provider {
        "claude-cli" | "agy-cli" => vec!["--effort".to_string(), wire.to_string()],
        // The harness path passes `--ignore-user-config`, so without this override a harness turn
        // runs at codex's built-in default while the user's own `model_reasoning_effort` is
        // deliberately not read — and the text path silently inherits whatever that file says.
        // Setting it explicitly makes both paths run at the rung Forge asked for.
        "codex-cli" => vec![
            "-c".to_string(),
            format!("model_reasoning_effort=\"{wire}\""),
        ],
        _ => Vec::new(),
    }
}

/// Whether a model REJECTS a custom `temperature`.
///
/// This is OpenAI's reasoning line and only that line: it refuses a temperature outright, effort or
/// no effort ("Unsupported parameter: 'temperature' is not supported with this model" — live, on
/// `gpt-5.6-luna`, 2026-09-02). `gpt-6` is on the list because Astra refuses it identically.
///
/// Deliberately SEPARATE from [`model_has_reasoning_control`]. One predicate used to answer both
/// questions, which is exactly why no non-OpenAI vendor ever received an effort: the only way to
/// grant Claude or Gemini a rung was to also declare that they reject a temperature, which they do
/// not.
///
/// The Kimi Code subscription endpoint (`kimi::`) is the other absolute refuser: every model it
/// serves — `k3`, `k3-256k`, `kimi-for-coding`, `kimi-for-coding-highspeed` — answers
/// `invalid temperature: only 1 is allowed for this model` (live, 2026-09-14), which killed every
/// Forge turn before a single token. Keyed on the namespace because `k3` names no vendor family.
///
/// Bedrock's Moonshot models refuse the field at any value, 1 included ("This model doesn't
/// support the temperature field", live on `global.moonshotai.kimi-k3`, 2026-09-23).
pub fn model_rejects_temperature(model: &str) -> bool {
    let m = model.to_lowercase();
    // The provider asks with genai's id, where Bedrock's namespace is already `bedrock_api`.
    let bedrock = m.starts_with("bedrock::") || m.starts_with("bedrock_api::");
    // SubQ Savant answers any temperature but 1 with 400 `unsupported_value`.
    if m.starts_with("kimi::") || m.starts_with("subq::") || (bedrock && m.contains("moonshot")) {
        return true;
    }
    ["o1", "o1-", "o3", "o3-", "o4", "o4-", "gpt-5", "gpt-6"]
        .iter()
        .any(|needle| m == *needle || m.contains(&format!("::{needle}")) || m.contains(needle))
        || m.contains("deepseek-r1")
        || m.contains("r1-")
        || m == "deepseek-r1"
}

/// Whether a custom temperature is refused *because reasoning is engaged this turn*.
///
/// Anthropic rejects a non-default temperature while extended thinking is on, and qwencloud's
/// Token Plan endpoint is thinking-only. Both accept a temperature perfectly well with reasoning
/// off — so this is conditional, where [`model_rejects_temperature`] is absolute.
pub fn thinking_forbids_temperature(model: &str) -> bool {
    let m = model.to_lowercase();
    m.contains("claude") || m.contains("anthropic") || m.contains("qwen")
}

/// Whether a model has a reasoning-effort control at all.
///
/// Every vendor family below ships one, and genai carries the field for the adapters that serve
/// them (`anthropic`, `gemini`, `bedrock`, `openai`, `openai_resp` — the last covering every
/// OpenAI-compatible provider). Listing families explicitly rather than defaulting to "everything"
/// keeps Forge from asking a model with no such control for a rung, which some providers answer
/// with a 400 rather than by ignoring the field.
pub fn model_has_reasoning_control(model: &str) -> bool {
    let m = model.to_lowercase();
    let has = |needle: &str| m.contains(needle);
    // OpenAI's reasoning line — and the generic markers any vendor may use in a model id.
    model_rejects_temperature(model)
        || has("thinking")
        || has("reasoning")
        || has("gpt-oss")
        // Anthropic: every modern Claude takes `--effort` / an extended-thinking budget.
        || has("claude")
        || has("opus")
        || has("sonnet")
        || has("haiku")
        || has("fable")
        // Google: Gemini 2.5 onward carries a thinking budget.
        || has("gemini")
        // xAI: Grok 3 onward takes reasoning_effort.
        || has("grok")
        // Open-weight reasoning families.
        || has("deepseek")
        || has("qwen")
        || has("glm")
        || has("minimax")
        || has("kimi")
        || has("nemotron")
        || has("magistral")
        || has("muse")
}

/// Split a Forge id into its provider namespace and bare model name.
pub fn split_id(id: &str) -> (&str, &str) {
    id.split_once("::").unwrap_or(("", id))
}

/// Whether this surface exposes any reasoning-effort control for this model.
///
/// Distinct from "is a rung being sent": an unpinned turn on a reasoning model sends nothing but
/// still HAS a control, while a non-reasoning model has none at any pin. A readout that conflates
/// the two renders an effort for a model that cannot have one.
pub fn has_control(id: &str) -> bool {
    let (provider, model) = split_id(id);
    !ladder(provider, model).is_empty()
}

/// Resolve a pin for a full Forge id.
pub fn resolve_id(id: &str, requested: Option<EffortLevel>) -> EffortDecision {
    let (provider, model) = split_id(id);
    resolve(provider, model, requested)
}

/// The wire spelling of a rung. White-hot is `max`: it asks the provider for the top reasoning
/// rung, and its additional lift is orchestration guidance in forge-core, not a provider setting.
pub fn wire_name(level: EffortLevel) -> &'static str {
    match level {
        EffortLevel::Low => "low",
        EffortLevel::Medium => "medium",
        EffortLevel::High => "high",
        EffortLevel::XHigh => "xhigh",
        EffortLevel::WhiteHot => "max",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subq_savant_is_asked_only_for_its_own_three_rungs_and_never_off() {
        use EffortLevel::*;
        let sent = |level| resolve_id("subq::subq-savant-1.4", Some(level)).sent;
        assert_eq!(sent(Low), Some(Low));
        assert_eq!(sent(Medium), Some(Low));
        assert_eq!(sent(High), Some(High));
        assert_eq!(sent(XHigh), Some(High));
        assert_eq!(sent(WhiteHot), Some(WhiteHot));
        assert_eq!(resolve_id("subq::subq-savant-1.4", None).sent, None);
        assert_eq!(ladder("subq", "subq-savant-latest"), KIMI_LADDER);
    }

    #[test]
    fn a_published_per_model_ladder_overrides_the_family_guess() {
        // InferHub's GLM-5.3 defines low/high only; the generic rule would offer low..xhigh.
        let id = "inferhub-test::cb/glm-5.3";
        let (provider, model) = split_id(id);
        assert_eq!(ladder(provider, model), &FULL_LADDER[..4]);
        register_discovered_ladders([(id.to_string(), levels_from_names(["high", "none", "low"]))]);
        assert_eq!(
            ladder(provider, model),
            [EffortLevel::Low, EffortLevel::High]
        );
        let d = resolve_id(id, Some(EffortLevel::Medium));
        assert_eq!(
            d.sent,
            Some(EffortLevel::Low),
            "medium rounds DOWN to an offered rung"
        );

        // Kimi K3 there accepts only `max`: every pin sends max, the one rung it has.
        let k3 = "inferhub-test::ocg/kimi-k3";
        register_discovered_ladders([(k3.to_string(), levels_from_names(["max"]))]);
        assert_eq!(
            resolve_id(k3, Some(EffortLevel::Low)).sent,
            Some(EffortLevel::WhiteHot)
        );

        // No published names is no evidence — the family rule stands.
        let other = "inferhub-test::glm-5.3";
        register_discovered_ladders([(other.to_string(), Vec::new())]);
        let (p, m) = split_id(other);
        assert_eq!(ladder(p, m), &FULL_LADDER[..4]);
    }

    #[test]
    fn a_max_pin_reaches_deepseek_and_kimi_as_max_without_a_published_ladder() {
        for id in [
            "inferhub-test2::alicn/deepseek-v4.1-flash",
            "deepseek::deepseek-v4-pro",
            "inferhub-test2::ali/kimi-k3",
        ] {
            let d = resolve_id(id, Some(EffortLevel::WhiteHot));
            assert_eq!(d.sent, Some(EffortLevel::WhiteHot), "{id}");
            assert_eq!(wire_name(d.sent.unwrap()), "max");
            assert_eq!(
                resolve_id(id, Some(EffortLevel::XHigh)).sent,
                Some(EffortLevel::High),
                "{id}: xhigh is not a rung there"
            );
        }
    }

    #[test]
    fn an_unpinned_session_sends_nothing_and_says_so() {
        // The failure this whole module exists to prevent: reporting a level as though the model
        // were running at it when Forge never sent one.
        let d = resolve_id("codex-oauth::gpt-6-astra", None);
        assert_eq!(d.sent, None);
        assert_eq!(d.reason, EffortReason::ProviderDefault);
        assert!(!d.is_forge_set());
    }

    #[test]
    fn a_supported_rung_is_sent_unchanged() {
        let d = resolve_id("codex-oauth::gpt-6-astra", Some(EffortLevel::Medium));
        assert_eq!(d.sent, Some(EffortLevel::Medium));
        assert_eq!(d.reason, EffortReason::AsRequested);
        assert!(d.is_forge_set());
    }

    #[test]
    fn a_pin_above_a_surfaces_ceiling_is_clamped_not_dropped() {
        // agy tops out at high. Dropping the field instead would silently hand the turn to agy's
        // own default, which is not the same thing as "as much effort as agy has".
        let d = resolve_id("agy-cli::gemini-3.8-flash", Some(EffortLevel::WhiteHot));
        assert_eq!(d.sent, Some(EffortLevel::High));
        assert_eq!(d.reason, EffortReason::ClampedToCeiling);
    }

    #[test]
    fn claude_takes_the_whole_ladder_including_the_top_rung() {
        // `claude --effort` documents low, medium, high, xhigh, max — the only surface that
        // accepts a distinct top rung, so white-hot reaches it unclamped.
        let d = resolve_id("claude-cli::opus", Some(EffortLevel::WhiteHot));
        assert_eq!(d.sent, Some(EffortLevel::WhiteHot));
        assert_eq!(d.reason, EffortReason::AsRequested);
        assert_eq!(wire_name(EffortLevel::WhiteHot), "max");
    }

    #[test]
    fn a_non_reasoning_model_reports_no_control_rather_than_a_level() {
        // A pin against a model with no reasoning knob must not render as an effort the model is
        // running at; it only affects Forge-side routing.
        let d = resolve_id("groq::llama-3.3-70b", Some(EffortLevel::High));
        assert_eq!(d.sent, None);
        assert_eq!(d.reason, EffortReason::NoControl);
        assert!(!d.is_forge_set());
    }

    #[test]
    fn every_vendor_with_a_reasoning_control_can_be_asked_for_a_rung() {
        // The gap this closes: only OpenAI's line and names literally containing
        // "thinking"/"reasoning" ever qualified, so Claude, Gemini, Grok and every open-weight
        // reasoning family silently received no rung on the generic path.
        for id in [
            "anthropic::claude-opus-5",
            "anthropic::claude-sonnet-4-5",
            "claude-cli::fable",
            "gemini::gemini-3.8-flash",
            "xai::grok-4",
            "openrouter::z-ai/glm-5.2",
            "qwencloud::qwen3.8-max-preview",
            "sambanova::MiniMax-M3",
            "nvidia::moonshotai/kimi-k3",
            "nvidia::nvidia/nemotron-3-super-120b-a12b",
            "mistral::magistral-medium-latest",
            "groq::openai/gpt-oss-120b",
            "opencode::muse-spark-1.3-contributor-free",
        ] {
            assert!(
                has_control(id),
                "{id} has a reasoning control and must get a rung"
            );
        }
    }

    #[test]
    fn a_plain_instruct_model_still_gets_no_rung() {
        // Broadening must not become "everything": a model with no such control answers a
        // reasoning field with a 400 on some providers rather than ignoring it.
        for id in [
            "groq::llama-3.3-70b-versatile",
            "nvidia::google/gemma-4-31b-it",
            "mistral::codestral-latest",
            "nvidia::meta/codellama-70b",
        ] {
            assert!(!has_control(id), "{id} has no reasoning control");
        }
    }

    #[test]
    fn rejecting_a_temperature_is_a_narrower_claim_than_having_a_rung() {
        // The conflation that caused the gap. Claude and Gemini take BOTH a rung and a
        // temperature; only OpenAI's line refuses the temperature outright.
        assert!(model_rejects_temperature("subq::subq-savant-1.4"));
        assert!(model_rejects_temperature("subq::subq-savant-latest"));
        assert!(!model_rejects_temperature(
            "openrouter::subq/subq-savant-1.4"
        ));
        assert!(model_rejects_temperature("openai::gpt-5.6-luna"));
        assert!(model_rejects_temperature("codex-oauth::gpt-6-astra"));
        for id in ["anthropic::claude-opus-5", "gemini::gemini-3.8-flash"] {
            assert!(has_control(id), "{id} takes a rung");
            assert!(
                !model_rejects_temperature(id),
                "{id} takes a temperature too — conflating these is what blocked its rung"
            );
        }
    }

    #[test]
    fn bedrock_moonshot_models_offer_no_effort_rung() {
        assert!(ladder("bedrock", "bedrock::global.moonshotai.kimi-k3").is_empty());
        assert!(!ladder("bedrock", "bedrock::us.anthropic.claude-opus-5-v1:0").is_empty());
    }

    #[test]
    fn bedrock_moonshot_models_refuse_any_temperature() {
        assert!(model_rejects_temperature(
            "bedrock::global.moonshotai.kimi-k3"
        ));
        assert!(model_rejects_temperature(
            "bedrock::moonshot.kimi-k2-thinking"
        ));
        assert!(model_rejects_temperature(
            "bedrock_api::global.moonshotai.kimi-k3"
        ));
        assert!(!model_rejects_temperature(
            "bedrock::us.anthropic.claude-sonnet-4-5-20250929-v1:0"
        ));
    }

    #[test]
    fn kimi_code_refuses_any_temperature_but_keeps_its_rung() {
        for id in [
            "kimi::k3",
            "kimi::k3-256k",
            "kimi::kimi-for-coding",
            "kimi::kimi-for-coding-highspeed",
        ] {
            assert!(model_rejects_temperature(id), "{id} only accepts 1");
            assert!(has_control(id), "{id} still takes reasoning_effort");
        }
    }

    #[test]
    fn kimi_code_ladder_is_its_published_low_high_max_not_the_generic_five() {
        // Kimi's own three rungs, mapped onto Forge levels whose wire spellings are low/high/max.
        assert_eq!(
            ladder("kimi", "k3"),
            &[EffortLevel::Low, EffortLevel::High, EffortLevel::WhiteHot]
        );
        assert_eq!(wire_name(EffortLevel::WhiteHot), "max");
        // Every slider position, in order. The rungs Kimi offers are sent verbatim; the ones it
        // does not (medium, xhigh) round DOWN to the nearest offered rung. Only an explicit
        // white-hot pin reaches `max` — the bug this pins down ran four of the five positions at
        // `max`, because an unoffered rung used to clamp UP to the ceiling.
        let sent = |level| resolve("kimi", "k3", Some(level)).sent;
        assert_eq!(sent(EffortLevel::Low), Some(EffortLevel::Low));
        assert_eq!(sent(EffortLevel::Medium), Some(EffortLevel::Low));
        assert_eq!(sent(EffortLevel::High), Some(EffortLevel::High));
        assert_eq!(sent(EffortLevel::XHigh), Some(EffortLevel::High));
        assert_eq!(sent(EffortLevel::WhiteHot), Some(EffortLevel::WhiteHot));
        assert_eq!(
            resolve("kimi", "k3", Some(EffortLevel::XHigh)).reason,
            EffortReason::ClampedToOffered
        );
    }

    #[test]
    fn rounding_down_leaves_every_prefix_ladder_exactly_as_it_was() {
        // The only unoffered rungs on a prefix ladder are the ones above its ceiling, so
        // round-down and the old clamp-to-ceiling agree — this is what makes the change safe.
        for (provider, model) in [
            ("agy-cli", ""),
            ("codex-oauth", "gpt-6-astra"),
            ("", "claude"),
        ] {
            let rungs = ladder(provider, model);
            let ceiling = *rungs.last().unwrap();
            for level in FULL_LADDER {
                let d = resolve(provider, model, Some(*level));
                let expected = if rungs.contains(level) {
                    *level
                } else {
                    ceiling
                };
                assert_eq!(d.sent, Some(expected), "{provider}/{model} at {level:?}");
            }
        }
    }

    #[test]
    fn anthropic_refuses_a_temperature_only_while_thinking_is_engaged() {
        // Conditional, not absolute: the same model takes one with reasoning off.
        assert!(thinking_forbids_temperature("anthropic::claude-opus-5"));
        assert!(thinking_forbids_temperature(
            "qwencloud::qwen3.8-max-preview"
        ));
        assert!(!thinking_forbids_temperature("gemini::gemini-3.8-flash"));
    }

    #[test]
    fn grok_over_oauth_is_asked_for_its_rung() {
        let d = resolve_id("xai-oauth::grok-4", Some(EffortLevel::High));
        assert_eq!(d.sent, Some(EffortLevel::High));
    }

    #[test]
    fn having_a_control_is_not_the_same_as_sending_a_rung() {
        // An unpinned reasoning model sends nothing but still has a knob; a non-reasoning model has
        // none at any pin. A readout that conflates these renders an effort for a model that
        // cannot have one.
        assert!(has_control("codex-oauth::gpt-6-astra"));
        assert!(!has_control("groq::llama-3.3-70b"));
        assert!(has_control("claude-cli::opus"));
    }

    #[test]
    fn a_reasoning_model_on_the_generic_path_still_gets_its_rung() {
        let d = resolve_id("explabs::gpt-6-astra", Some(EffortLevel::High));
        assert_eq!(d.sent, Some(EffortLevel::High));
        assert_eq!(d.reason, EffortReason::AsRequested);
    }
}
