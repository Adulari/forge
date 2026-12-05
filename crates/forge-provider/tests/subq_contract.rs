//! SubQ Savant request shape and error mapping, against a loopback server. No key, no network.
//! The resolver mirrors the real custom-provider one: `subq::<model>` becomes an OpenAI-adapter
//! call on the bare model name, redirected to the mock.

use forge_provider::{
    CompletionOptions, GenAiProvider, Provider, ProviderError, StreamEvent, ToolSpec,
};
use forge_types::{EffortLevel, Message};
use genai::adapter::AdapterKind;
use genai::resolver::{AuthData, Endpoint};
use genai::{Client, ModelIden, ServiceTarget};
use httpmock::prelude::*;
use serde_json::json;

const MODEL: &str = "subq::subq-savant-1.4";

fn client_pointed_at(base: String) -> Client {
    Client::builder()
        .with_service_target_resolver_fn(move |t: ServiceTarget| {
            let bare = t.model.model_name.namespace_and_name().1.to_string();
            Ok::<ServiceTarget, genai::resolver::Error>(ServiceTarget {
                endpoint: Endpoint::from_owned(format!("{base}/")),
                auth: AuthData::from_single("test-key"),
                model: ModelIden::new(AdapterKind::OpenAI, bare),
            })
        })
        .build()
}

const ANSWER_WITH_REASONING: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning\":\"thinking it over\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":3,\"total_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":4}}}\n\n",
    "data: [DONE]\n\n",
);

fn tool() -> [ToolSpec; 1] {
    [ToolSpec {
        name: "read_file".into(),
        description: "read".into(),
        schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
    }]
}

async fn sent_body(opts: CompletionOptions) -> (serde_json::Value, Vec<String>, u64) {
    let server = MockServer::start_async().await;
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded = seen.clone();
    let _m = server.mock(|when, then| {
        when.method(POST)
            .path("/chat/completions")
            .is_true(move |req| {
                recorded.lock().unwrap().push(req.body_string());
                true
            });
        then.status(200)
            .header("content-type", "text/event-stream")
            .body(ANSWER_WITH_REASONING);
    });
    let provider = GenAiProvider::with_client(client_pointed_at(server.base_url()));
    let mut reasoning = Vec::new();
    let res = provider
        .complete_with(MODEL, &[Message::user("go")], &tool(), &opts, &mut |ev| {
            if let StreamEvent::Reasoning(r) = ev {
                reasoning.push(r);
            }
        })
        .await
        .expect("completes");
    assert_eq!(res.content, "done");
    let bodies = seen.lock().unwrap().clone();
    let body = serde_json::from_str(&bodies[0]).unwrap();
    (body, reasoning, res.usage.cached_input_tokens.unwrap_or(0))
}

#[tokio::test]
async fn the_request_never_carries_a_param_subq_rejects() {
    let (body, reasoning, cached) = sent_body(CompletionOptions {
        effort: Some(EffortLevel::WhiteHot),
        temperature: Some(0.2),
        require_tool_call: true,
        max_output_tokens: Some(256),
        frequency_penalty: Some(0.5),
        presence_penalty: Some(0.5),
        ..Default::default()
    })
    .await;
    let obj = body.as_object().unwrap();
    // temperature must be 1 or absent: Forge omits it.
    assert!(!obj.contains_key("temperature"), "{body}");
    // forcing a tool call is a 400 on SubQ; only auto/none exist.
    assert!(!obj.contains_key("tool_choice"), "{body}");
    for rejected in [
        "logprobs",
        "top_logprobs",
        "logit_bias",
        "functions",
        "function_call",
        "web_search_options",
        "frequency_penalty",
        "presence_penalty",
        "max_completion_tokens",
    ] {
        assert!(!obj.contains_key(rejected), "{rejected} was sent: {body}");
    }
    // max_tokens, floored so reasoning cannot consume the whole reply.
    assert_eq!(obj["max_tokens"], 16_000, "{body}");
    assert_eq!(obj["reasoning_effort"], "max", "{body}");
    assert!(obj.contains_key("tools"));
    // `reasoning` deltas surface as reasoning content; cached tokens are reported.
    assert_eq!(reasoning.concat(), "thinking it over");
    assert_eq!(cached, 4);
}

#[tokio::test]
async fn effort_pins_land_on_low_high_or_max_and_never_off() {
    for (pin, wire) in [
        (EffortLevel::Low, "low"),
        (EffortLevel::Medium, "low"),
        (EffortLevel::High, "high"),
        (EffortLevel::XHigh, "high"),
        (EffortLevel::WhiteHot, "max"),
    ] {
        let (body, ..) = sent_body(CompletionOptions {
            effort: Some(pin),
            ..Default::default()
        })
        .await;
        assert_eq!(body["reasoning_effort"], wire, "{pin:?}");
    }
    let (body, ..) = sent_body(CompletionOptions::default()).await;
    assert!(
        body.get("reasoning_effort").is_none(),
        "unpinned sends nothing: {body}"
    );
    assert!(
        body.get("max_tokens").is_none(),
        "no cap configured, none sent: {body}"
    );
}

async fn error_for(status: u16, body: serde_json::Value) -> ProviderError {
    let server = MockServer::start_async().await;
    let _m = server.mock(|when, then| {
        when.method(POST).path("/chat/completions");
        then.status(status).json_body(body);
    });
    GenAiProvider::with_client(client_pointed_at(server.base_url()))
        .complete(MODEL, &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect_err("must fail")
}

#[tokio::test]
async fn subq_error_codes_map_to_the_right_failure_class() {
    let busy = error_for(
        429,
        json!({"error":{"message":"model is busy","type":"rate_limit_error","code":"model_rejected_request"}}),
    )
    .await;
    assert!(matches!(busy, ProviderError::Overloaded { .. }), "{busy:?}");
    assert!(!busy.is_permanent());

    let overloaded = error_for(
        529,
        json!({"error":{"message":"overloaded","code":"model_overloaded"}}),
    )
    .await;
    assert!(
        matches!(overloaded, ProviderError::Overloaded { .. }),
        "{overloaded:?}"
    );
    assert!(overloaded.is_retryable() && !overloaded.is_permanent());

    let rate = error_for(
        429,
        json!({"error":{"message":"slow down","code":"rate_limit_exceeded"}}),
    )
    .await;
    assert!(
        matches!(rate, ProviderError::RateLimited { .. }),
        "{rate:?}"
    );

    let credits = error_for(
        402,
        json!({"error":{"message":"out of credit","code":"insufficient_credits"}}),
    )
    .await;
    assert!(matches!(credits, ProviderError::Auth(_)), "{credits:?}");

    let not_allowed = error_for(
        403,
        json!({"error":{"message":"not allowed","code":"model_not_allowed"}}),
    )
    .await;
    assert!(
        matches!(not_allowed, ProviderError::NoModelAccess(_)),
        "{not_allowed:?}"
    );
    assert!(not_allowed.is_permanent());
}
