//! `DELETE /api/providers/{provider}/keys/{suffix}`: remove one stored key of a provider, chosen
//! by the masked suffix the providers page already shows.

use super::*;

/// `POST`/`DELETE` on a provider's keys, plus removal of one key by its masked suffix.
pub(in crate::serve) fn key_routes(base: &str) -> axum::Router<Arc<DaemonState>> {
    use axum::routing::{delete, post};
    axum::Router::new()
        .route(
            &format!("{base}/api/providers/{{provider}}/keys"),
            post(store_provider_key).delete(remove_provider_keys),
        )
        .route(
            &format!("{base}/api/providers/{{provider}}/keys/{{suffix}}"),
            delete(remove_provider_key),
        )
}

async fn remove_provider_key(
    State(state): State<Arc<DaemonState>>,
    Path((provider, suffix)): Path<(String, String)>,
) -> Response {
    let store = state.store.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let provider = validate_provider_id(&provider)?;
        if !known_keyed_provider(provider) {
            return Err(format!("'{provider}' is not a keyed provider"));
        }
        let _mutation = mutation_lock()
            .lock()
            .map_err(|_| "configuration mutation lock is poisoned".to_string())?;
        match forge_config::remove_api_key_by_suffix(provider, &suffix)
            .map_err(|error| error.to_string())?
        {
            forge_config::KeyRemoval::Removed { remaining } => {
                after_credential_change(&store, provider, false);
                Ok(remaining)
            }
            forge_config::KeyRemoval::NotFound => Err(format!(
                "no stored {provider} key ends with {suffix}; environment keys cannot be removed here"
            )),
            forge_config::KeyRemoval::Ambiguous { matches } => Err(format!(
                "{matches} stored {provider} keys end with {suffix}; remove them all instead"
            )),
        }
    })
    .await;
    let notice = match &result {
        Ok(Ok(remaining)) => Some(format!("Removed one stored key; {remaining} remain.")),
        _ => None,
    };
    mutation_response(
        &state.store,
        result.map(|inner| inner.map(|_| ())),
        notice,
        false,
        "could not remove provider key",
    )
    .await
}
