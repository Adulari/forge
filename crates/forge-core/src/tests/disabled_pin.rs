//! A disabled model or provider cannot be pinned, and the refusal says how to switch it back on.

use super::*;

fn session_with_disabled(entries: &[&str]) -> Session {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.mesh.disabled = entries.iter().map(|e| e.to_string()).collect();
    Session::start(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(MockProvider),
        Arc::new(FixedRouter {
            model: "ollama::main".into(),
            fallbacks: vec![],
        }),
        ToolRegistry::with_core_tools_in(dir.path()),
        Box::new(HeadlessPresenter::new(false)),
        config,
        dir.path().to_str().unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn pinning_a_disabled_model_or_provider_is_refused_with_the_way_back() {
    let mut session = session_with_disabled(&["openai", "gemini::flash"]);

    let by_provider = session
        .request_model_switch(Some("openai::gpt-5".into()), "command")
        .await
        .unwrap_err();
    assert!(
        by_provider.contains("forge auth openai --enable"),
        "{by_provider}"
    );

    let by_model = session
        .request_model_switch(Some("ollama::main, gemini::flash".into()), "command")
        .await
        .unwrap_err();
    assert!(
        by_model.contains("forge models --enable gemini::flash"),
        "{by_model}"
    );
    assert_eq!(
        session.pinned_model(),
        None,
        "a refused pin changes nothing"
    );

    session
        .request_model_switch(Some("ollama::main".into()), "command")
        .await
        .unwrap();
    assert!(session.pinned_model().is_some());
}
