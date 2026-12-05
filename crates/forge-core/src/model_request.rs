//! Provider request, stream handling, and failover policy for a model-loop step.

use super::*;

/// The first-event deadline for a side call that sends `messages` (the whole transcript, for the
/// final-answer and architect calls) on `model`: `idle`, raised to a long-prefill model's allowance
/// for a prompt this size so a multi-million-token SubQ prompt is not cut before its first token.
pub(crate) fn side_call_first_event(
    model: &str,
    idle: std::time::Duration,
    messages: &[Message],
) -> std::time::Duration {
    first_event_deadline(
        model,
        idle,
        idle.as_secs(),
        forge_provider::rough_prompt_tokens(messages),
    )
}
use crate::failure_verdict::{
    any_credentials_available, classify_attempt_failure, failure_verdict, in_set_advance_reason,
    pinned_failure_error, rejected_model_error,
};
use crate::model_stream::handle_stream_event;

mod failover_chain;
use failover_chain::{admit_paced_held, advance_to_next_usable, warn_paced_held_skips};

pub(super) const PACING_LAST_RESORT_RATIONALE: &str = "last resort: pacing hold overridden";

#[allow(clippy::too_many_arguments)]
pub(super) async fn request_provider_response(
    session: &mut Session,
    active_model: &mut String,
    specs: &[ToolSpec],
    decision: Option<&forge_mesh::RoutingDecision>,
    reuse_response_chain: bool,
    stream_idle: std::time::Duration,
    checkpoint_ctx: &forge_provider::CheckpointContext,
    verify_attempts: usize,
    in_plan_mode: bool,
    proposed_plan: &mut Option<forge_types::PlanProposal>,
    tools_ran: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    inspect_ran: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    mutations_ran: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    bridge_build_fight: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    verification_ledger: &std::sync::Arc<std::sync::Mutex<VerificationLedger>>,
    bridge_observations: &std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<String, std::collections::VecDeque<VerificationObservation>>,
        >,
    >,
    mcp_tools_unavailable: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    explicit_pin: bool,
    failover_enabled: bool,
    default_cooldown: std::time::Duration,
    chain: &mut std::vec::IntoIter<String>,
    paced_held: &[String],
    paced_held_warned: &mut bool,
    last_resort_used: &mut bool,
    compact_retries: &mut usize,
    transient_retries: &mut u32,
    rate_limit_waits: &mut u32,
    pinned_turn: bool,
    pinned_rl_attempts: &mut u32,
    pinned_rl_waited: &mut std::time::Duration,
    pinned_outage_attempts: &mut u32,
    pinned_outage_waited: &mut std::time::Duration,
    pinned_outage_last_error: &mut Option<String>,
    step: usize,
) -> Result<(u64, forge_provider::ModelResponse), CoreError> {
    crate::turn_trace::step_phase(step, "request");
    let tools_before = tools_ran.load(std::sync::atomic::Ordering::Relaxed);
    let mut attempted = std::collections::HashSet::new();
    let mut failures = Vec::new();
    // Whether any failure of this round of the chain was something waiting cannot cure. Only a
    // chain that failed wholly as an outage is waited out (outage_wait.rs).
    let mut non_outage_failure = false;
    // Models the chain reached while subscription pacing holds them: parked here, tried only
    // once every non-held candidate is exhausted (see `admit_paced_held`).
    let mut deferred_held: Vec<String> = Vec::new();
    // Stream the reply, with transparent failover for this step's completion.
    let mut failover_hop = 0u32;
    // Consecutive token throttles on this request, and the compactions spent on them. Local: both
    // describe one request's retries, not the turn.
    let mut throttles = throttle_recovery::TokenThrottles::default();
    // The whole chain is down: wait for the head model on the slow schedule, then start the chain
    // again from it. Dispatch does not consult the bench, so the head is always probed, and
    // fallbacks rejoin as their short benches expire. The model's reservation is released first:
    // another session queues on it for at most five minutes, and these sleeps run far longer.
    macro_rules! wait_out_dead_chain {
        ($e:expr, $d:expr, $reservation:ident) => {
            drop($reservation);
            if !non_outage_failure
                && session
                    .wait_out_outage(&$d.model, &$e, std::time::Duration::ZERO)
                    .await
            {
                *active_model = $d.model.clone();
                *chain = $d.fallbacks.clone().into_iter();
                attempted.clear();
                failures.clear();
                deferred_held.clear();
                *last_resort_used = false;
                failover_hop = 0;
                continue;
            }
            if !non_outage_failure {
                if let Some(down) = session.provider_down_error(&$d.model, &$e) {
                    return Err(down);
                }
            }
        };
    }
    let resp = loop {
        // Bound what we send to the active model's context window (fetched/heuristic), so a
        // long conversation can't overflow it — which otherwise fails the turn as
        // "unavailable" on every model in the chain. Re-trimmed per model so failover to a
        // smaller-window model still fits. The immutable borrow ends before the block below.
        let sent = session.request_transcript(active_model, specs).await;
        let sent = session.apply_vision_policy(active_model, sent).await;
        session.cache.stage(active_model, &sent, specs);
        let cache_key = session.main_loop_cache_key(active_model, specs, &checkpoint_ctx.session);
        // Auto-routed completions reserve a model before dispatch so independent sessions
        // can distribute across the fallback chain. Explicit pins deliberately bypass this
        // scheduler: their existing pin outage/failover policy remains authoritative.
        let only = chain.len() == 0 && deferred_held.is_empty();
        let reservation =
            crate::model_wait::reserve(&session.store, active_model, explicit_pin, only).await;
        let reserved = reservation.is_some();
        // Pre-dispatch key backstop: a model can reach here with NO provider key via a path
        // that isn't key-filtered (the last-resort fallback, or an architect editor/planner
        // default). Dispatching it just yields a no-auth genai "Resolver error" surfaced raw
        // to the user (the "groq for everything" report on a box with no groq key). Instead
        // synthesize a permanent Auth failure so the existing failover branch EXCLUDES it and
        // advances to a usable model. `has_api_key` is true for keyless providers (ollama,
        // the claude/codex bridges), so a legitimate bridge turn is never short-circuited.
        let attempt_started_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64);
        let attempt_started = std::time::Instant::now();
        // The recovery line belongs before the answer it unblocked, so the first stream event
        // announces it instead of the end of the response.
        let mut live_recovery = session.outage_since();
        let recovery_announced = std::sync::atomic::AtomicBool::new(false);
        let result = if !explicit_pin && reservation.is_none() {
            Err(forge_provider::ProviderError::Unavailable(format!(
                "model '{active_model}' is serving another session"
            )))
        } else if forge_config::is_model_disabled(active_model, &session.config.mesh.disabled)
            || !forge_config::has_api_key(forge_config::provider_of(active_model))
        {
            Err(forge_provider::ProviderError::Auth(format!(
                "model '{}' is disabled or has no API key configured for provider '{}'",
                active_model,
                forge_config::provider_of(active_model)
            )))
        } else {
            crate::error_report::note_request(active_model, session.temper().label());
            session.presenter.emit(PresenterEvent::ProviderRequest {
                model: active_model.clone(),
                step,
            });
            // Mesh's chosen rung wins over the raw pin: it was selected from this model's MEASURED
            // effort ladder with the pin already applied as a ceiling, so it is the pin refined by
            // evidence rather than a value competing with it. The pin is the fallback for a model
            // mesh has no ladder for, and `None` still sends nothing. Adaptive effort may then
            // lower it for the step after a read-only round.
            let effort = session.adaptive_effort_for(
                active_model.as_str(),
                decision.and_then(|d| d.effort).or(session.pinned_effort),
            );
            let provider = &session.provider;
            let presenter = &mut session.presenter;
            // Bump on every stream event so the idle watchdog can distinguish a live
            // stream from a stalled half-open connection — a stall fails over (below)
            // instead of hanging the turn forever.
            let activity = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let act = std::sync::Arc::clone(&activity);
            let active_tools = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let active = std::sync::Arc::clone(&active_tools);
            let tools = std::sync::Arc::clone(tools_ran);
            let inspects = std::sync::Arc::clone(inspect_ran);
            let mutations = std::sync::Arc::clone(mutations_ran);
            let build_fight = std::sync::Arc::clone(bridge_build_fight);
            let verification = std::sync::Arc::clone(verification_ledger);
            let pending_observations = std::sync::Arc::clone(bridge_observations);
            let tools_unavailable = std::sync::Arc::clone(mcp_tools_unavailable);
            let suppress_assistant_text = verify_attempts > 0;
            // A failed attempt's events belong to no response: each attempt starts a fresh trace.
            *session.bridge_trace.lock().unwrap() = Default::default();
            let mut sink = |ev: StreamEvent| {
                if let Some(since) = live_recovery.take() {
                    let down = tokio::time::Instant::now().saturating_duration_since(since);
                    presenter.emit(PresenterEvent::Warning(crate::outage_wait::recovery_text(
                        active_model,
                        down,
                    )));
                    presenter.emit(PresenterEvent::ProviderRecovered {
                        model: active_model.clone(),
                        down_secs: down.as_secs(),
                    });
                    recovery_announced.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                handle_stream_event(
                    ev,
                    presenter.as_mut(),
                    suppress_assistant_text,
                    in_plan_mode,
                    proposed_plan,
                    &act,
                    &active,
                    &tools,
                    &inspects,
                    &mutations,
                    &build_fight,
                    &verification,
                    &pending_observations,
                    &tools_unavailable,
                    &session.bridge_trace,
                );
            };
            let completion_opts = CompletionOptions {
                effort,
                temperature: Some(crate::repetition_temperature(session.repetition_pressure)),
                frequency_penalty: crate::repetition_frequency_penalty(session.repetition_pressure),
                presence_penalty: crate::repetition_presence_penalty(session.repetition_pressure),
                checkpoint: Some(checkpoint_ctx.clone()),
                prompt_cache_key: Some(cache_key),
                reuse_response_chain,
                response_chain_prefix_tokens: completion_prefix_tokens(&sent, specs),
                require_tool_call: std::mem::take(&mut session.require_tool_call),
                echo_reasoning: session.config.harness.family_echoes_reasoning(active_model),
                ..CompletionOptions::default()
            };
            let fut =
                provider.complete_with(active_model, &sent, specs, &completion_opts, &mut sink);
            let base_idle = crate::droid_loop::silence_window_in(&session.config, stream_idle);
            let stream_idle = crate::effective_stream_idle(&**provider, active_model, base_idle);
            // CLI bridges own a longer idle budget (process spawn, MCP boot, `--resume` load), so
            // the first-event deadline must not undercut it.
            let secs = session.config.mesh.first_event_timeout_secs;
            let prompt = completion_opts.response_chain_prefix_tokens;
            let first_event = if stream_idle > base_idle {
                stream_idle
            } else {
                crate::first_event_deadline(active_model, stream_idle, secs, prompt)
            };
            let guarded = crate::stream_with_first_event_timeout(
                fut,
                &activity,
                Some(&active_tools),
                stream_idle,
                first_event,
            );
            crate::bridge_trace::until_killed(
                guarded,
                &session.bridge_trace,
                forge_provider::is_cli_bridge(active_model),
            )
            .await
        };
        if let Err(error) = &result {
            let error_kind = crate::model_failure_record::error_kind(error);
            let _ = session.store.record_mesh_outcome(&MeshOutcome {
                session_id: session.id.clone(),
                model: active_model.clone(),
                tier: decision.map_or(TaskTier::Standard, |d| d.tier),
                started_at: attempt_started_at,
                completed_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs() as i64),
                latency_ms: attempt_started.elapsed().as_millis() as u64,
                outcome: "failure".to_string(),
                error_kind: Some(error_kind.to_string()),
                failover_hop,
                tool_calls: 0,
                verified_completion: false,
            });
        }
        match result {
            Ok(r) => {
                let _ = session.store.record_mesh_outcome(&MeshOutcome {
                    session_id: session.id.clone(),
                    model: active_model.clone(),
                    tier: decision.map_or(TaskTier::Standard, |d| d.tier),
                    started_at: attempt_started_at,
                    completed_at: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |elapsed| elapsed.as_secs() as i64),
                    latency_ms: attempt_started.elapsed().as_millis() as u64,
                    outcome: "success".to_string(),
                    error_kind: None,
                    failover_hop,
                    tool_calls: r.tool_calls.len() as u32,
                    verified_completion: !r.wants_tools(),
                });
                // A completed turn retires this model's bench AND its provider's auth exclusion:
                // the strongest possible liveness evidence, produced for free. Nothing else in the
                // runtime re-probes, so before this a wrong exclusion outlived every observation
                // that contradicted it.
                let _ = session.store.clear_health_after_success(active_model);
                session.outage_recovered(
                    active_model,
                    recovery_announced.load(std::sync::atomic::Ordering::SeqCst),
                );
                if !r.content.is_empty() && r.wants_tools() {
                    session.presenter.emit(PresenterEvent::AssistantDone);
                }
                break r;
            }
            Err(e) if failover_enabled && !reserved && !explicit_pin => {
                // Another session owns this model's reservation. This is scheduling
                // pressure, not provider health: immediately advance the existing chain
                // without benching a healthy shared model.
                let mut picked = advance_to_next_usable(
                    session,
                    chain,
                    paced_held,
                    None,
                    None,
                    true,
                    &mut deferred_held,
                )
                .await?;
                warn_paced_held_skips(session, &deferred_held, paced_held_warned);
                let mut pacing_override = false;
                if picked.is_none() && !*last_resort_used {
                    picked = admit_paced_held(session, &mut deferred_held).await?;
                    pacing_override = picked.is_some();
                    *last_resort_used |= pacing_override;
                }
                match picked {
                    Some(next) => {
                        session.presenter.emit(PresenterEvent::Routing {
                            tier: decision
                                .map(|d| d.tier.as_str().to_string())
                                .unwrap_or_default(),
                            model: next.clone(),
                            effort: decision.and_then(|d| d.effort),
                            rationale: if pacing_override {
                                format!("{PACING_LAST_RESORT_RATIONALE}: {active_model} busy")
                            } else {
                                format!("model busy: {active_model}")
                            },
                        });
                        *active_model = next;
                        failover_hop = failover_hop.saturating_add(1);
                        *transient_retries = 0;
                        continue;
                    }
                    None => return Err(e.into()),
                }
            }
            // Context-overflow self-heal — a SEPARATE arm, NOT nested in the `is_retryable`
            // arm below where it used to sit DEAD: an over-window input is a non-retryable
            // `Request` error (is_retryable() == false), so that guard never admitted it and
            // the turn failed hard instead of recovering. Overflow IS recoverable: lower the
            // usable window and retry the SAME healthy model so `transcript_with_preamble_and_tools`
            // trims the sent view harder. Non-destructive (the stored transcript is untouched)
            // and convergent even when our o200k estimate diverges from the model's own
            // tokenizer — each retry multiplies the cap down. Bounded by `compact_retries`.
            Err(e) if *compact_retries < 3 && e.is_context_overflow() => {
                *compact_retries += 1;
                session.presenter.emit(PresenterEvent::Warning(format!(
                "{active_model}: input exceeded the context window — trimming context and retrying"
            )));
                throttle_recovery::shrink_context(session, active_model).await;
                continue;
            }
            Err(e) if failover_enabled && (e.is_retryable() || e.is_context_overflow()) => {
                // Persist PERMANENT failures before applying pinned-model policy. A strict pin
                // correctly makes *this* turn fail rather than switch models, but the finding
                // outlives the turn: an expired credential applies to every alias of the
                // provider, and a capability / no-access failure applies to the model on every
                // future mesh decision. Both `FailTurn` and the exhausted-backoff branches below
                // return early, so recording after them left a pinned `--model` run with no
                // health row at all.
                let permanent = e.is_permanent();
                attempted.insert(active_model.clone());
                failures.push(classify_attempt_failure(&e));
                non_outage_failure |= !crate::outage_wait::is_outage(&e);
                if permanent {
                    session.record_model_failure(active_model, &e, default_cooldown);
                }
                // A transient failure other than an explicit provider outage (for example
                // a dropped stream) gets a short same-model retry. An `Unavailable`
                // response is already a shared health signal: bench it and immediately
                // advance the fallback chain instead of delaying every concurrent turn.
                if session.same_model_retry_due(active_model, &e, *transient_retries)
                    && !e.is_permanent()
                    && !e.is_rate_limited()
                    && !e.is_context_overflow()
                {
                    *transient_retries += 1;
                    let backoff =
                        std::time::Duration::from_millis(500u64 << (*transient_retries - 1));
                    // Use ModelSearch (status-bar indicator, not chat history) so transient
                    // retries don't spam the scrollback. The spinner already signals "working".
                    session.presenter.emit(PresenterEvent::ModelSearch {
                        model: active_model.clone(),
                        retrying: true,
                    });
                    tokio::time::sleep(backoff).await;
                    continue;
                }
                // Strict pin semantics (harness-robustness wave 2, fix 2): the single
                // chooser for what this error may do given pin state. An explicit pin
                // forbids cross-model failover — `mesh.pin_failover = true` is the escape
                // hatch that restores the old switch-away behaviour end to end. The outage
                // gate (`mesh.pin_outage_wait_secs > 0`) is folded into `transient_outage`
                // here rather than inside the arm below, so `0` collapses straight to
                // `FailTurn` — no separate disabled-outage branch to keep in sync.
                // Context overflow is excluded even though it rides `Unavailable`: after
                // the compact retries above are spent, waiting can never shrink the input,
                // so backing off would burn the whole outage budget on a lost cause.
                let transient_outage =
                    !e.is_permanent() && !e.is_rate_limited() && !e.is_context_overflow();
                let attended = session.presenter.is_attended();
                match failover_policy(
                    pinned_turn,
                    session.config.mesh.pin_failover,
                    e.is_rate_limited(),
                    transient_outage && session.config.mesh.pin_outage_wait_secs > 0,
                    // A pin cannot make a dead ACCOUNT usable: an expired credential or a
                    // billing wall fails identically on every retry and on every model of that
                    // provider, so honouring the pin here only converts a recoverable turn into
                    // a dead one. A genuine capability mismatch is NOT included — that one is
                    // about the pinned model itself and must still surface.
                    e.is_credential_failure(),
                ) {
                    FailoverPolicy::SwitchModels => {} // fall through to wait/bench/chain
                    // Pinned rate-limit backoff (fix 1): a pin must pin. Retry the SAME
                    // model on the documented schedule (5s/15s/45s, then 60s-capped, ±20%
                    // jitter, ≤6 attempts, ≤180s total — the PINNED_RL_* constants),
                    // honoring a server `Retry-After` verbatim when the error carried one.
                    // Multi-credential rotation already ran inside the provider (one
                    // next-key retry for API keys in genai_provider.rs, one next-account
                    // retry for OAuth in xai_oauth.rs), so by the time the error reaches
                    // this loop every configured key/account is limited and waiting is the
                    // only same-model option left.
                    FailoverPolicy::BackoffSameModel if e.is_rate_limited() => {
                        let retry_after = match &e {
                            forge_provider::ProviderError::RateLimited { retry_after, .. } => {
                                *retry_after
                            }
                            _ => None,
                        };
                        let attempt = *pinned_rl_attempts + 1;
                        let compacting = throttles.observe(&e);
                        let jitter = wall_clock_jitter();
                        let delay = pinned_backoff_delay(attempt, retry_after, jitter);
                        let budget = std::time::Duration::from_secs(PINNED_RL_TOTAL_WAIT_SECS);
                        if attempt <= PINNED_RL_MAX_ATTEMPTS && *pinned_rl_waited + delay <= budget
                        {
                            *pinned_rl_attempts = attempt;
                            *pinned_rl_waited += delay;
                            throttle_recovery::announce_backoff(
                                session,
                                active_model,
                                &e,
                                (delay, attempt, PINNED_RL_MAX_ATTEMPTS),
                                compacting,
                            )
                            .await;
                            session.presenter.emit(PresenterEvent::ModelSearch {
                                model: active_model.clone(),
                                retrying: true,
                            });
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        // Backoff budget exhausted. `/model a,b` documents that a SET fails
                        // over within itself, and `route_with_pin_set` already confined
                        // `chain` to the other set members — so spend the backoff on the
                        // model the user put first, then move to the next one rather than
                        // failing a turn the user supplied an alternative for. Waiting first
                        // is deliberate: a set is usually free-then-paid, and switching on the
                        // first 429 would abandon the free tier the ordering asked for.
                        if !chain.as_slice().is_empty() {
                            session.presenter.emit(PresenterEvent::Warning(format!(
                                "{active_model}: still rate limited after \
                             {pinned_rl_attempts} backoff retries — moving to the next model \
                             in the pinned set"
                            )));
                            *pinned_rl_attempts = 0;
                            *pinned_rl_waited = std::time::Duration::ZERO;
                        } else {
                            // Nothing left in the set: fail with the REAL error rather than
                            // silently running a different model than the pin.
                            session.presenter.emit(PresenterEvent::Warning(format!(
                                "{active_model}: still rate limited after \
                             {pinned_rl_attempts} backoff retries — failing the turn \
                             (pinned model; cross-model failover disabled). `/model a,b` pins a SET and fails over WITHIN it, `/model` alone unpins, or `mesh.pin_failover = true` allows full mesh fallback"
                            )));
                            return Err(e.into());
                        }
                    }
                    // Transient outage (Unavailable, typically) that survived the hot
                    // same-model retries above (pinned-outage-resilience §1): same
                    // schedule as the RL backoff, but its OWN, longer budget
                    // (`mesh.pin_outage_wait_secs`, default 600s) via separate counters —
                    // an outage recovers in minutes, not on a signaled `Retry-After`, and
                    // must not eat into (or be eaten by) the RL budget above. The match
                    // above already gated `mesh.pin_outage_wait_secs > 0` into
                    // `transient_outage`, so this arm never runs with the budget disabled.
                    FailoverPolicy::BackoffSameModel => {
                        // An outage is worth waiting minutes for; a REJECTION is not. A provider
                        // that answers the same error text twice in a row, each time within
                        // `DETERMINISTIC_REJECTION_WINDOW` of the request, is not unreachable —
                        // it is refusing this model (live case: OpenCode Go returned an identical
                        // `500 Internal server error` in 0.4s for a model served on a different
                        // endpoint, and a pinned turn sat in "recovering provider" for 6m47s).
                        // Surface the real text and fail the turn instead of burning the budget.
                        let overloaded = e.is_overloaded();
                        let message = e.to_string();
                        // A refused connection or a failed lookup is instant and identical every
                        // time too, but nothing answered: that is the network, never a refusal.
                        let fast = attempt_started.elapsed() <= DETERMINISTIC_REJECTION_WINDOW
                            && !e.is_unreachable();
                        let repeated = !overloaded
                            && pinned_outage_last_error.as_deref() == Some(message.as_str());
                        *pinned_outage_last_error = (fast && !overloaded).then(|| message.clone());
                        // One fast refusal of a pin no catalog lists is already the answer.
                        let unverified = session.unverified_models.contains(active_model);
                        let rejected = !overloaded && fast && (repeated || unverified);
                        let reject_advance = rejected && !chain.as_slice().is_empty();
                        if rejected && !reject_advance {
                            return Err(rejected_model_error(active_model, &e, repeated, attended));
                        }
                        let attempt = *pinned_outage_attempts + 1;
                        let jitter = wall_clock_jitter();
                        let delay = if overloaded {
                            throttle_recovery::overload_delay(attempt, e.retry_after(), jitter)
                        } else {
                            pinned_backoff_delay(attempt, None, jitter)
                        };
                        // A busy gateway can take seconds to say so: that time is spent budget.
                        let spent = attempt_started.elapsed() * u32::from(overloaded);
                        let budget = std::time::Duration::from_secs(
                            session.config.mesh.pin_outage_wait_secs,
                        );
                        if !reject_advance
                            && (!overloaded || attempt <= throttle_recovery::OVERLOAD_MAX_ATTEMPTS)
                            && *pinned_outage_waited + delay + spent <= budget
                        {
                            *pinned_outage_attempts = attempt;
                            *pinned_outage_waited += delay + spent;
                            throttle_recovery::announce_outage_wait(
                                session,
                                active_model,
                                &e,
                                throttle_recovery::OutageWait {
                                    delay,
                                    attempt,
                                    waited: *pinned_outage_waited,
                                    budget,
                                },
                            );
                            session.presenter.emit(PresenterEvent::ModelSearch {
                                model: active_model.clone(),
                                retrying: true,
                            });
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        // Outage budget exhausted: same in-set advance as the rate-limit
                        // branch above, for the same reason.
                        if !chain.as_slice().is_empty() {
                            session.presenter.emit(PresenterEvent::Warning(format!(
                                "{active_model}: {} — moving to the next model in the pinned set",
                                in_set_advance_reason(reject_advance, repeated)
                            )));
                            *pinned_outage_attempts = 0;
                            *pinned_outage_waited = std::time::Duration::ZERO;
                            *pinned_outage_last_error = None;
                        } else {
                            // The hot budget is spent and nothing else can serve a pin: keep
                            // re-sending the real request on the slow schedule until the
                            // outage allowance ends (outage_wait.rs).
                            if session
                                .wait_out_outage(active_model, &e, *pinned_outage_waited)
                                .await
                            {
                                continue;
                            }
                            if let Some(down) = session.provider_down_error(active_model, &e) {
                                return Err(down);
                            }
                            session.presenter.emit(PresenterEvent::Warning(format!(
                                "{active_model}: still {} after \
                             {pinned_outage_attempts} backoff retries — failing the turn \
                             (pinned model; cross-model failover disabled). `/model a,b` pins a SET and fails over WITHIN it, `/model` alone unpins, or `mesh.pin_failover = true` allows full mesh fallback",
                                if e.is_overloaded() { "busy" } else { "unreachable" }
                            )));
                            return Err(e.into());
                        }
                    }
                    FailoverPolicy::FailTurn => {
                        // A pinned model with a permanent incapability, or a transient
                        // outage with `mesh.pin_outage_wait_secs = 0` (outage backoff
                        // disabled), can't serve this turn, and switching models is
                        // forbidden: surface the real error.
                        return Err(pinned_failure_error(active_model, e, attended));
                    }
                }
                // Rate-limit on the current (best-ranked) model with a SHORT reset: WAIT for
                // it to reset and retry the SAME model instead of degrading to a lower-ranked
                // (or, pre-strict, paid) one. This is the per-minute free-tier case
                // (NIM/Groq/Gemini) — "retry when it's reset", not an instant fall to a worse
                // model. Bounded by a per-turn wait budget and a cap on the reset length, so a
                // long/daily quota (or a model that stays limited) still falls through to the
                // normal bench + failover below.
                let wait_cap =
                    std::time::Duration::from_secs(session.config.mesh.rate_limit_wait_secs);
                if pinned_turn
                    && e.is_rate_limited()
                    && !wait_cap.is_zero()
                    && *rate_limit_waits < MAX_RATE_LIMIT_WAITS
                {
                    let reset = e.cooldown(default_cooldown);
                    if reset <= wait_cap {
                        *rate_limit_waits += 1;
                        session.presenter.emit(PresenterEvent::Warning(format!(
                            "{active_model}: rate-limited — waiting {}s for reset, then retrying",
                            reset.as_secs().max(1)
                        )));
                        session.presenter.emit(PresenterEvent::ModelSearch {
                            model: active_model.clone(),
                            retrying: true,
                        });
                        tokio::time::sleep(reset).await;
                        continue;
                    }
                }
                // Auth failures exclude the whole provider; permanent capability / no-access
                // failures exclude only this model; transient failures take a short bench.
                // Permanent ones were already recorded above, before the pin policy.
                if !permanent {
                    session.record_model_failure(active_model, &e, default_cooldown);
                }
                // Drive the single animated "finding a model" indicator instead of emitting
                // one scrollback warning per hop (the failover spam). It clears itself when
                // real output begins; the chain-exhausted case below still surfaces an error.
                session.presenter.emit(PresenterEvent::ModelSearch {
                    model: active_model.clone(),
                    retrying: false,
                });
                // Lazy 429-skip: the chain is in strict mesh-rank order, but a rate limit is
                // usually provider-wide, so trying the failed provider's lower-ranked
                // siblings next would just 429 again. ONLY on a rate-limit, skip this
                // provider's remaining chain entries and cross to the next provider; every
                // other failure keeps rank order intact. (Without this, dropping the old
                // provider-interleave would re-expose the 429-storm the interleave guarded.)
                let skip_provider = if e.is_rate_limited() || e.is_auth() {
                    Some(forge_config::provider_of(active_model).to_string())
                } else {
                    None
                };
                // Advance down the chain to the next model we can use. A model whose window
                // still holds the conversation is used immediately; one that's too small is
                // a switch that needs (lossy) compaction, so it's gated by consent
                // (Yes/No/Always) — "No" skips it and we keep looking for one that fits.
                let freshly_benched = session.store.current_benched().unwrap_or_default();
                let picked = advance_to_next_usable(
                    session,
                    chain,
                    paced_held,
                    skip_provider.as_deref(),
                    Some(&freshly_benched),
                    false,
                    &mut deferred_held,
                )
                .await?;
                warn_paced_held_skips(session, &deferred_held, paced_held_warned);
                let Some(d) = decision else {
                    return Err(CoreError::Internal(
                        "failover engaged without a routing decision".into(),
                    ));
                };
                match picked {
                    Some(next) => {
                        session.presenter.emit(PresenterEvent::Routing {
                            tier: d.tier.as_str().to_string(),
                            model: next.clone(),
                            effort: d.effort,
                            rationale: format!("failover from {active_model}"),
                        });
                        session.note_cli_bridge_once(&next);
                        *active_model = next;
                        failover_hop = failover_hop.saturating_add(1);
                        *transient_retries = 0;
                        continue;
                    }
                    // Chain exhausted: ONE last-resort attempt, guarded by `last_resort_used`.
                    // A pacing-HELD model (healthy, merely over pace) comes before the
                    // least-dead benched model, with the override named in the rationale.
                    None if !deferred_held.is_empty() && !*last_resort_used => {
                        // One hop per turn: 126 codex calls ran under this override (2026-09-02).
                        *last_resort_used = true;
                        match admit_paced_held(session, &mut deferred_held).await? {
                            Some(next) => {
                                session.presenter.emit(PresenterEvent::Routing {
                                    tier: d.tier.as_str().to_string(),
                                    model: next.clone(),
                                    effort: d.effort,
                                    rationale: format!(
                                        "{PACING_LAST_RESORT_RATIONALE}: failover from \
                                         {active_model}, every non-held model exhausted"
                                    ),
                                });
                                *active_model = next;
                                failover_hop = failover_hop.saturating_add(1);
                                *transient_retries = 0;
                                continue;
                            }
                            None => {
                                wait_out_dead_chain!(e, d, reservation);
                                let reason = e.reason();
                                session.presenter.emit(PresenterEvent::Warning(format!(
                                    "{active_model} {reason} — model chain exhausted: {e}"
                                )));
                                return Err(CoreError::NoHealthyModel {
                                    verdict: failure_verdict(
                                        &failures,
                                        any_credentials_available(),
                                    ),
                                    model: active_model.clone(),
                                    reason,
                                    last_error: e.to_string(),
                                });
                            }
                        }
                    }
                    None => match session.last_resort_model(&attempted, *last_resort_used) {
                        Some(m) => {
                            *last_resort_used = true;
                            session.presenter.emit(PresenterEvent::Routing {
                                tier: d.tier.as_str().to_string(),
                                model: m.clone(),
                                effort: d.effort,
                                rationale: "last-resort: least-recently-benched model".to_string(),
                            });
                            *active_model = m;
                            failover_hop = failover_hop.saturating_add(1);
                            *transient_retries = 0;
                            continue;
                        }
                        // Nothing left to try. The per-hop failure only ever surfaced as a
                        // status-bar `ModelSearch`, so without this the provider's real,
                        // actionable message (expired credential, capability failure) was
                        // dropped and the user was told to wait out a rate limit that
                        // doesn't exist. Mirror `advance_fallback`'s terminal warning and
                        // carry the error into the returned CoreError.
                        None => {
                            wait_out_dead_chain!(e, d, reservation);
                            let reason = e.reason();
                            session.presenter.emit(PresenterEvent::Warning(format!(
                                "{active_model} {reason} — model chain exhausted: {e}"
                            )));
                            return Err(CoreError::NoHealthyModel {
                                verdict: failure_verdict(&failures, any_credentials_available()),
                                model: active_model.clone(),
                                reason,
                                last_error: e.to_string(),
                            });
                        }
                    },
                }
            }
            // A pass with no failover (a guard or hook re-drive, architect mode's editor pass,
            // `mesh.failover = false`) used to fail the whole turn on the first transient error,
            // after the answer had already been given. There is no other model to hop to, so the
            // same model is retried: 2 retries, 500 ms then 1 s (or the server's own pause).
            Err(e)
                if !failover_enabled
                    && *transient_retries < MAX_TRANSIENT_RETRIES
                    && matches!(
                        e,
                        forge_provider::ProviderError::Unavailable(_)
                            | forge_provider::ProviderError::Overloaded { .. }
                    )
                    && !e.is_context_overflow() =>
            {
                *transient_retries += 1;
                let backoff = e
                    .retry_after()
                    .map(|d| d.min(std::time::Duration::from_secs(30)))
                    .unwrap_or_else(|| {
                        std::time::Duration::from_millis(500u64 << (*transient_retries - 1))
                    });
                session.presenter.emit(PresenterEvent::ModelSearch {
                    model: active_model.clone(),
                    retrying: true,
                });
                tokio::time::sleep(backoff).await;
                continue;
            }
            Err(e) => {
                // Paths that never enter the failover arm above — `mesh.failover = false`, or a
                // re-run with no routing decision — still have to leave a health trace for a
                // PERMANENT failure. Without it the model stays fully ranked and the next turn
                // picks it again, which is exactly how a groq id the account cannot call kept
                // being routed to for two days.
                if e.is_permanent() {
                    session.record_model_failure(active_model, &e, default_cooldown);
                }
                return Err(e.into());
            }
        }
    };
    crate::turn_trace::step_phase(step, "response complete");
    Ok((tools_before, resp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure_verdict::AttemptFailure;

    fn test_session() -> Session {
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let config = Config::default();
        Session::start(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(forge_provider::MockProvider),
            Arc::new(HeuristicRouter::new(config.clone())),
            ToolRegistry::with_core_tools_in(workspace),
            Box::new(forge_tui::HeadlessPresenter::new(false)),
            config,
            workspace.to_str().expect("workspace path is UTF-8"),
        )
        .unwrap()
    }

    const DEAD: &str = "groq::llama-3.3-70b-versatile";
    const SIBLING: &str = "groq::groq/compound-mini";

    /// The predicate `advance_to_next_usable` skips a candidate on. Asserted here rather than by
    /// driving a chain: the verdict is process-global, and this crate's test binary shares it with
    /// many fixtures that route to bridge ids, so a test that recorded one would change their
    /// failover. The verdict's own behaviour is covered in `forge_provider::cli_provider`.
    #[test]
    fn the_failover_skip_never_applies_to_a_non_bridge_provider() {
        for model in [
            DEAD,
            SIBLING,
            "anthropic::claude-opus-4-8",
            "ollama::llama3",
        ] {
            assert!(
                !forge_provider::bridge_credentials_known_absent(forge_config::provider_of(model)),
                "{model} has no CLI bridge, so the bridge filter must never remove it"
            );
        }
    }

    /// The reported defect: after the turn failed, `select count(*) from model_health where model
    /// like '%llama%'` was 0, so ranking and failover were free to pick the model again — and did.
    /// A permanent model-specific failure must leave exactly one row, for the MODEL.
    #[test]
    fn permanent_model_failures_bench_the_model_and_leave_siblings_routable() {
        for error in [
            forge_provider::ProviderError::NoModelAccess(
                "The model `llama-3.3-70b-versatile` does not exist or you do not have access to it."
                    .into(),
            ),
            forge_provider::ProviderError::Capability("no tool support".into()),
        ] {
            let session = test_session();
            session.record_model_failure(DEAD, &error, std::time::Duration::from_secs(120));

            let health = session.store.current_benched().unwrap();
            assert!(health.is_benched(DEAD), "{error:?} left no health row");
            assert!(
                !health.is_benched(SIBLING),
                "{error:?} took a working sibling on the same provider down with it"
            );

            let rows = session.store.current_benched_report().unwrap();
            assert_eq!(rows.len(), 1, "{error:?} wrote more than the model's row");
            assert_eq!(rows[0].0, DEAD);
            assert!(
                rows[0].2.starts_with("excluded:"),
                "a permanent failure is an exclusion, not a short bench: {}",
                rows[0].2
            );
        }
    }

    /// Counter-case for the scope assertion above. A capability failure is a fact about one model;
    /// a *single* auth failure is only a guess about a credential, so it takes the same model scope
    /// until a measurably older failure corroborates it. Escalation to provider scope needs a
    /// backdated prior row, which only the store can write, so it is asserted there rather than
    /// here — see `model_health_store`'s `provider_auth_failed_before` tests.
    #[test]
    fn a_lone_auth_failure_does_not_take_the_provider_down_with_it() {
        let session = test_session();
        session.record_model_failure(
            DEAD,
            &forge_provider::ProviderError::Auth("invalid api key".into()),
            std::time::Duration::from_secs(120),
        );

        let health = session.store.current_benched().unwrap();
        assert!(health.is_benched(DEAD));
        assert!(
            !health.is_benched(SIBLING),
            "one failed call must not disable an entire subscription"
        );
    }

    /// A rate limit keeps the short, server-signalled cooldown — it must not be swept into the
    /// permanent-exclusion path along with a model the account cannot call.
    #[test]
    fn rate_limits_keep_their_short_transient_bench() {
        let session = test_session();
        session.record_model_failure(
            DEAD,
            &forge_provider::ProviderError::RateLimited {
                message: "slow down".into(),
                retry_after: Some(std::time::Duration::from_secs(7)),
            },
            std::time::Duration::from_secs(120),
        );

        let rows = session.store.current_benched_report().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            !rows[0].2.starts_with("excluded:"),
            "a rate limit is transient: {}",
            rows[0].2
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let remaining = rows[0].1 - now;
        assert!(
            (1..=7).contains(&remaining),
            "expected the 7s server cooldown, got {remaining}s"
        );
        assert_eq!(
            session.store.soonest_unbenched().unwrap().as_deref(),
            Some(DEAD),
            "a transient bench stays eligible for the last-resort model; an exclusion does not"
        );
    }

    #[test]
    fn watchdog_stalls_record_no_output_reason_in_health() {
        let session = test_session();
        session.record_model_failure(
            DEAD,
            &forge_provider::ProviderError::Unavailable(
                "`agy` produced no output for 120s — killed (stalled; agy stream-json idle budget)"
                    .into(),
            ),
            std::time::Duration::from_secs(120),
        );

        let rows = session.store.current_benched_report().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].2, "produced no output for 120s");
    }

    #[test]
    fn no_model_access_counts_as_a_capability_failure_in_the_verdict() {
        assert_eq!(
            classify_attempt_failure(&forge_provider::ProviderError::NoModelAccess("x".into())),
            AttemptFailure::Capability
        );
    }
}

#[cfg(test)]
mod side_call_first_event_tests {
    use super::*;

    fn big(bytes: usize) -> Vec<Message> {
        vec![Message::user("x".repeat(bytes))]
    }

    #[test]
    fn a_huge_transcript_on_subq_gets_the_prefill_allowance() {
        let idle = std::time::Duration::from_secs(180);
        let got = side_call_first_event("subq::subq-savant-1.4", idle, &big(6_000_000));
        // 6 MB ~ 2M tokens: 120 s + 500 s.
        assert!(got.as_secs() >= 600, "got {got:?}");
    }

    #[test]
    fn a_small_transcript_or_another_model_keeps_the_idle_window() {
        let idle = std::time::Duration::from_secs(180);
        assert_eq!(
            side_call_first_event("subq::subq-savant-1.4", idle, &big(100)).as_secs(),
            180
        );
        assert_eq!(
            side_call_first_event("kimi::k3", idle, &big(6_000_000)),
            idle
        );
    }
}
