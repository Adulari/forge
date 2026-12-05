//! What a reasoning rung COSTS, and choosing a rung on value rather than quality alone.
//!
//! [`bench::select_rung`](crate::bench::select_rung) picks the cheapest rung that is not measurably
//! worse — a rule that never looks at price, because none was available. It therefore cannot express
//! the thing that actually decides a rung: GPT-6 Astra's `high` costs 1.22x its `medium` and is its
//! best coding rung, while `max` costs 2.22x for a coding index BELOW `high`. One of those is worth
//! buying and the other is not, and quality alone cannot tell them apart.
//!
//! ## Where the cost numbers come from, and where they do not
//!
//! Artificial Analysis publishes "Cost per Intelligence Index Task" per effort variant, which is
//! exactly the right quantity — but only on its public site and its Pro API tier. The free tier
//! (verified against a real key: indices, two latency figures, output speed, three price-per-token
//! fields, nothing else) has no cost-per-task and no output-token count, and a model's price PER
//! TOKEN is identical across its rungs, so the free feed cannot express a rung's cost at all.
//!
//! So the seed table below carries only ladders whose published figures are known, and Forge's own
//! measured usage overrides it as real data accrues. A model with neither is NOT routed on a guessed
//! cost: it falls back to the quality-band rule. An invented cost curve would look exactly like a
//! measured one to every caller, and would quietly misroute every model it covered.
//!
//! A rejected alternative, recorded so it is not retried: deriving reasoning tokens from
//! `time_to_first_answer_token x output_tokens_per_second`. The ladders it produces look plausible
//! and rise monotonically, but they are wrong — it implied Astra's max burns 95x medium, where the
//! published cost-per-task ratio is 2.2x. Time to first token is not a token count.

use crate::bench::BenchEffort;
use forge_types::EffortLevel;

/// Index points of quality one is willing to pay for per DOUBLING of cost.
///
/// Calibrated on the one fully-published ladder (GPT-6 Astra) and chosen from the stable middle of
/// its range: at 1.0 a coding turn takes `high` (its best coding rung, +22% cost) and a reasoning
/// turn takes `xhigh` (`max` buys +0.4 index for +39% cost). Below ~0.8 both run to `max`; above
/// ~1.5 both collapse to `low`.
pub const VALUE_LAMBDA: f64 = 1.0;

/// Published cost-per-task ladders, normalised so the model's cheapest rated rung is 1.0.
///
/// Deliberately tiny. Only GPT-6 Astra's full ladder is published per-rung; every other model is
/// listed at a single rung, which says nothing about the SHAPE of its ladder. Adding a family here
/// means its per-rung figures were actually read off a source, not interpolated.
const PUBLISHED: &[(&str, &[(BenchEffort, f64)])] = &[(
    // artificialanalysis.ai "Cost per Intelligence Index Task", read 2026-09-05:
    // low $0.63, medium $1.16, high $1.41, xhigh $1.85, max $2.57.
    "gpt-6-astra",
    &[
        (BenchEffort::Low, 1.000),
        (BenchEffort::Medium, 1.841),
        (BenchEffort::High, 2.238),
        (BenchEffort::XHigh, 2.937),
        (BenchEffort::Max, 4.079),
    ],
)];

/// The relative cost of running `model` at `rung`, or `None` when it is not known.
///
/// The scale is arbitrary but consistent WITHIN one model — only ratios between a model's own rungs
/// are ever used, so a per-model normalisation is enough and no cross-model comparison is implied.
pub fn published_cost_ratio(model: &str, rung: BenchEffort) -> Option<f64> {
    let want = crate::bench::tokens(model);
    PUBLISHED
        .iter()
        .find(|(family, _)| {
            let fam = crate::bench::tokens(family);
            !fam.is_empty() && fam.iter().all(|t| want.contains(t))
        })
        .and_then(|(_, ladder)| {
            ladder
                .iter()
                .find(|(r, _)| *r == rung)
                .map(|(_, ratio)| *ratio)
        })
}

/// Whether any cost is known for this model's ladder, i.e. whether a value-based choice is possible.
pub fn has_cost_data(model: &str) -> bool {
    published_cost_ratio(model, BenchEffort::Medium).is_some()
        || published_cost_ratio(model, BenchEffort::Low).is_some()
}

/// Choose a rung on VALUE: the one maximising `quality - lambda * log2(cost / cheapest cost)`.
///
/// Deliberately a value function over all rungs rather than a greedy climb. A greedy walk stops at
/// the first step that fails the threshold, so one weak early step hides every good step after it —
/// on Astra's real ladder that collapses the answer to `low`, because `low -> medium` is the
/// weakest link even though `medium -> high` is worth buying.
///
/// Returns `None` when no rung has a known cost; the caller must then fall back to the quality-only
/// rule rather than assume a cost.
pub fn select_rung_by_value(
    model: &str,
    ladder: &[(BenchEffort, crate::bench::BenchScore)],
    ceiling: Option<EffortLevel>,
    code_heavy: bool,
    lambda: f64,
) -> Option<EffortLevel> {
    let cap = ceiling.map(BenchEffort::from_level);
    let priced: Vec<(BenchEffort, f64, f64)> = ladder
        .iter()
        .filter(|(rung, _)| rung.to_level().is_some())
        .filter(|(rung, _)| cap.is_none_or(|cap| *rung <= cap))
        .filter_map(|(rung, score)| {
            let quality = score.quality(code_heavy);
            published_cost_ratio(model, *rung).map(|cost| (*rung, quality, cost))
        })
        .collect();
    let cheapest = priced
        .iter()
        .map(|(_, _, cost)| *cost)
        .fold(f64::INFINITY, f64::min);
    if !cheapest.is_finite() {
        return None;
    }
    priced
        .iter()
        .max_by(|a, b| {
            let value = |(_, q, c): &(BenchEffort, f64, f64)| q - lambda * (c / cheapest).log2();
            value(a).total_cmp(&value(b))
        })
        .and_then(|(rung, _, _)| rung.to_level())
}

/// The exact rung configured for `model` via `[model_effort]`, resolved against what the provider
/// actually offers.
///
/// Kept a pure function of the configured text so the precedence rule is testable without touching
/// process-wide config. An unparseable value yields `None` (the mesh's own choice stands) rather
/// than a guess, and a rung the provider does not offer is resolved down to one it does — the same
/// treatment any pin gets.
fn configured_rung(model: &str, configured: Option<&str>) -> Option<EffortLevel> {
    let level = EffortLevel::parse(configured?)?;
    forge_types::effort::resolve_id(model, Some(level)).sent
}

/// The rung mesh would run `model` at, for surfaces that need the answer OUTSIDE a routing
/// decision — the statusline the moment a pin lands, and the pin picker's best-value marking.
///
/// Same rule the router uses: value first, quality-band fallback, then resolved against the
/// provider surface so it can never name a rung the route cannot be asked for.
pub fn best_value_rung(
    catalog: &crate::catalog::ModelCatalog,
    model: &str,
    ceiling: Option<EffortLevel>,
    code_heavy: bool,
) -> Option<EffortLevel> {
    // An exact `[model_effort]` entry is an instruction, not a ceiling: it wins outright, before
    // any benchmark reasoning. The measured ladder describes only the rungs somebody rated, which
    // is not the same set the provider offers — Kimi Code serves low/high/max but is rated only at
    // low and max, so the rule below can never choose its `high` however it is pinned. Asking for a
    // rung the provider documents should not require a benchmark to exist for it.
    if let Some(rung) = configured_rung(model, forge_config::model_effort_for(model).as_deref()) {
        return Some(rung);
    }
    let ladder = offered_rungs(model, catalog.effort_ladder_for(model));
    let selected = select_rung_by_value(model, &ladder, ceiling, code_heavy, VALUE_LAMBDA)
        .or_else(|| crate::bench::select_rung(&ladder, ceiling, code_heavy))?;
    forge_types::effort::resolve_id(model, Some(selected)).sent
}

/// The measured rungs this provider can actually be asked for.
///
/// Choosing among rungs the route cannot send scored a model on one rung and ran it on another:
/// InferHub's GLM-5.3 accepts low/high, the feed rates low/max, so the rule picked `max` on max's
/// quality and the resolver then sent `high` — a rung with no measurement at all, ranked as if it
/// were the best one. Filtering first makes the choice, the score and the wire agree. When no rated
/// rung is offered the ladder is empty, and callers fall back to the model's single score.
fn offered_rungs(
    model: &str,
    ladder: Vec<(BenchEffort, crate::bench::BenchScore)>,
) -> Vec<(BenchEffort, crate::bench::BenchScore)> {
    ladder
        .into_iter()
        .filter(|(rung, _)| {
            rung.to_level().is_some_and(|level| {
                forge_types::effort::resolve_id(model, Some(level)).sent == Some(level)
            })
        })
        .collect()
}

/// One rung of a model, described for a human choosing between them.
#[derive(Debug, Clone, PartialEq)]
pub struct RungChoice {
    pub rung: BenchEffort,
    /// The rung Forge would actually request (the ladder rung resolved against the provider).
    pub level: EffortLevel,
    /// Measured quality on the metric asked for.
    pub quality: f64,
    /// Cost relative to this model's cheapest rated rung, when known.
    pub cost_ratio: Option<f64>,
    /// Whether this is the value pick.
    pub best_value: bool,
}

/// Describe every rung of `model` for a chooser UI, best-value marked.
///
/// Returns fewer than two entries when there is nothing to choose between — the caller should then
/// not present a second step at all rather than show a list of one.
pub fn rung_choices(
    catalog: &crate::catalog::ModelCatalog,
    model: &str,
    ceiling: Option<EffortLevel>,
    code_heavy: bool,
) -> Vec<RungChoice> {
    let ladder = catalog.effort_ladder_for(model);
    let best = best_value_rung(catalog, model, ceiling, code_heavy);
    let cap = ceiling.map(BenchEffort::from_level);
    let cheapest = ladder
        .iter()
        .filter_map(|(rung, _)| published_cost_ratio(model, *rung))
        .fold(f64::INFINITY, f64::min);
    ladder
        .iter()
        .filter(|(rung, _)| rung.to_level().is_some())
        .filter(|(rung, _)| cap.is_none_or(|cap| *rung <= cap))
        .filter_map(|(rung, score)| {
            // The level is resolved against the provider, so a rung the route cannot be asked for
            // is never offered as a choice.
            let level = forge_types::effort::resolve_id(model, rung.to_level()).sent?;
            Some(RungChoice {
                rung: *rung,
                level,
                quality: score.quality(code_heavy),
                cost_ratio: published_cost_ratio(model, *rung)
                    .filter(|_| cheapest.is_finite())
                    .map(|c| c / cheapest),
                best_value: Some(level) == best,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{BenchEffort, BenchScore};

    /// GPT-6 Astra's real quality ladder, verbatim from the live feed.
    fn astra_ladder() -> Vec<(BenchEffort, BenchScore)> {
        [
            (BenchEffort::NonReasoning, 47.8, 76.2),
            (BenchEffort::Low, 49.3, 75.7),
            (BenchEffort::Medium, 52.2, 76.7),
            (BenchEffort::High, 53.4, 77.1),
            (BenchEffort::XHigh, 54.3, 75.9),
            (BenchEffort::Max, 54.7, 76.9),
        ]
        .into_iter()
        .map(|(rung, intelligence, coding)| {
            (
                rung,
                BenchScore {
                    intelligence,
                    coding,
                    coding_estimated: false,
                },
            )
        })
        .collect()
    }

    const ASTRA: &str = "codex-oauth::gpt-6-astra";

    #[test]
    fn an_exact_model_effort_reaches_rungs_the_benchmark_ladder_cannot() {
        // The case this exists for. Kimi Code serves low/high/max; the feed rates only low and max,
        // so the benchmark rule can never return `high` at any pin. An explicit entry can.
        assert_eq!(
            configured_rung("kimi::k3", Some("high")),
            Some(EffortLevel::High)
        );
        assert_eq!(
            configured_rung("kimi::k3", Some("max")),
            Some(EffortLevel::WhiteHot),
            "`max` is Kimi's own name for its top rung"
        );
        // A rung the provider does not offer resolves down to one it does, never up.
        assert_eq!(
            configured_rung("kimi::k3", Some("medium")),
            Some(EffortLevel::Low)
        );
        // Nothing configured, or nonsense: the mesh's own best-value choice stands.
        assert_eq!(configured_rung("kimi::k3", None), None);
        assert_eq!(configured_rung("kimi::k3", Some("turbo")), None);
        assert_eq!(configured_rung("kimi::k3", Some("")), None);
    }

    /// Kimi K3's real ladder. The feed rates it at exactly TWO rungs — verified in
    /// `benchmarks.json` on 2026-09-14: "Kimi K3 (low)" and "Kimi K3 (max)". There is no medium,
    /// high or xhigh measurement, which is what makes it the interesting case: a gapped ladder.
    fn kimi_k3_ladder() -> Vec<(BenchEffort, BenchScore)> {
        [
            (BenchEffort::Low, 30.5, 72.0),
            (BenchEffort::Max, 43.8, 76.2),
        ]
        .into_iter()
        .map(|(rung, intelligence, coding)| {
            (
                rung,
                BenchScore {
                    intelligence,
                    coding,
                    coding_estimated: false,
                },
            )
        })
        .collect()
    }

    #[test]
    fn a_ceiling_below_a_gapped_ladders_top_does_not_leave_the_model_at_max() {
        let ladder = kimi_k3_ladder();
        // Uncapped, max is the honest pick: 4.2 coding points above low, far outside the band.
        assert_eq!(
            crate::bench::select_rung(&ladder, None, true),
            Some(EffortLevel::WhiteHot),
            "uncapped, the measurably better rung wins"
        );
        // Every ceiling below the top must fall to the only lower rated rung — never stay at max.
        // This is the mechanism a Kimi session depends on: its ladder has nothing between low and
        // max, so a pin anywhere under the top can only mean low.
        for cap in [
            EffortLevel::Low,
            EffortLevel::Medium,
            EffortLevel::High,
            EffortLevel::XHigh,
        ] {
            assert_eq!(
                crate::bench::select_rung(&ladder, Some(cap), true),
                Some(EffortLevel::Low),
                "ceiling {cap:?} must cap the rung, not pin max"
            );
        }
    }

    #[test]
    fn a_coding_turn_buys_the_cheap_step_to_the_best_coding_rung() {
        // high is Astra's best coding rung and costs only 1.22x medium — worth buying. This is the
        // answer the quality-only rule could not reach: it stopped at medium because it could not
        // see that the step was cheap.
        assert_eq!(
            select_rung_by_value(ASTRA, &astra_ladder(), None, true, VALUE_LAMBDA),
            Some(EffortLevel::High)
        );
    }

    #[test]
    fn a_reasoning_turn_stops_below_the_top_rung() {
        // max buys +0.4 intelligence for +39% cost; xhigh is the value pick.
        assert_eq!(
            select_rung_by_value(ASTRA, &astra_ladder(), None, false, VALUE_LAMBDA),
            Some(EffortLevel::XHigh)
        );
    }

    #[test]
    fn a_weak_first_step_does_not_hide_the_good_step_after_it() {
        // The greedy-walk bug this formulation exists to avoid: low -> medium is Astra's weakest
        // step (+1.0 coding for 1.84x cost), and a rule that stops at the first failing step would
        // answer `low` and never consider that medium -> high is cheap and worth taking.
        let picked = select_rung_by_value(ASTRA, &astra_ladder(), None, true, VALUE_LAMBDA);
        assert_ne!(picked, Some(EffortLevel::Low));
    }

    #[test]
    fn the_ceiling_still_caps_a_value_pick() {
        assert_eq!(
            select_rung_by_value(
                ASTRA,
                &astra_ladder(),
                Some(EffortLevel::Medium),
                false,
                VALUE_LAMBDA
            ),
            Some(EffortLevel::Medium)
        );
    }

    #[test]
    fn rung_choices_mark_exactly_one_best_value_and_price_it() {
        use crate::catalog::ModelCatalog;
        let mut b = crate::bench::BenchmarkScores::new();
        b.insert("GPT-6 Astra (low)", 49.3, 75.7);
        b.insert("GPT-6 Astra (medium)", 52.2, 76.7);
        b.insert("GPT-6 Astra (high)", 53.4, 77.1);
        b.insert("GPT-6 Astra (xhigh)", 54.3, 75.9);
        b.insert("GPT-6 Astra (max)", 54.7, 76.9);
        let catalog = ModelCatalog::new(vec![ASTRA.to_string()]).with_benchmarks(Some(b));

        let choices = rung_choices(&catalog, ASTRA, None, true);
        assert_eq!(choices.len(), 5, "one row per requestable rung");
        assert_eq!(
            choices.iter().filter(|c| c.best_value).count(),
            1,
            "exactly one row is the value pick"
        );
        let best = choices.iter().find(|c| c.best_value).expect("a best");
        assert_eq!(best.level, EffortLevel::High, "coding's value pick");
        // Every rung is priced relative to the cheapest, so the UI can show the trade.
        assert!(choices.iter().all(|c| c.cost_ratio.is_some()));
        let cheapest = choices.iter().find(|c| c.rung == BenchEffort::Low).unwrap();
        assert!((cheapest.cost_ratio.unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_chosen_rung_is_one_the_route_can_send_so_choice_score_and_wire_agree() {
        // Real shapes: the feed rates GLM-5.3 at low (34.3) and max (44.8); InferHub's
        // `cb/glm-5.3` publishes reasoning_levels ["low","high"]. Picking `max` on max's quality
        // and then sending the clamped `high` scored the model on a rung it never ran.
        use crate::catalog::ModelCatalog;
        let id = "inferhub-rungtest::cb/glm-5.3";
        forge_types::effort::register_discovered_ladders([(
            id.to_string(),
            vec![EffortLevel::Low, EffortLevel::High],
        )]);
        let mut b = crate::bench::BenchmarkScores::new();
        b.insert("GLM-5.3 (Low)", 34.3, 60.0);
        b.insert("GLM-5.3 (Max)", 44.8, 74.8);
        let catalog = ModelCatalog::new(vec![id.to_string()]).with_benchmarks(Some(b));
        assert_eq!(
            best_value_rung(&catalog, id, None, false),
            Some(EffortLevel::Low),
            "max is not sendable here; low is the only measured rung the route offers"
        );
    }

    #[test]
    fn a_ceiling_hides_the_rungs_it_forbids_from_the_chooser() {
        use crate::catalog::ModelCatalog;
        let mut b = crate::bench::BenchmarkScores::new();
        b.insert("GPT-6 Astra (low)", 49.3, 75.7);
        b.insert("GPT-6 Astra (medium)", 52.2, 76.7);
        b.insert("GPT-6 Astra (max)", 54.7, 76.9);
        let catalog = ModelCatalog::new(vec![ASTRA.to_string()]).with_benchmarks(Some(b));
        let choices = rung_choices(&catalog, ASTRA, Some(EffortLevel::Medium), false);
        assert!(
            choices.iter().all(|c| c.level != EffortLevel::WhiteHot),
            "a rung above the ceiling must not be offered: {choices:?}"
        );
    }

    #[test]
    fn a_model_with_no_published_cost_yields_nothing_rather_than_a_guess() {
        // The safety property: no cost data means the caller falls back to the quality rule. An
        // invented curve would be indistinguishable from a measured one to every caller.
        assert!(!has_cost_data("anthropic::claude-opus-5"));
        assert_eq!(
            select_rung_by_value(
                "anthropic::claude-opus-5",
                &astra_ladder(),
                None,
                true,
                VALUE_LAMBDA
            ),
            None
        );
    }

    #[test]
    fn lambda_moves_the_pick_in_the_direction_it_should() {
        let ladder = astra_ladder();
        // Caring less about cost buys more effort; caring more buys less.
        assert_eq!(
            select_rung_by_value(ASTRA, &ladder, None, false, 0.3),
            Some(EffortLevel::WhiteHot)
        );
        assert_eq!(
            select_rung_by_value(ASTRA, &ladder, None, false, 5.0),
            Some(EffortLevel::Low)
        );
    }
}
