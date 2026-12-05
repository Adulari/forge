//! The sentence a refusal uses to say a model is switched off and how to switch it back on.

use crate::is_model_disabled;

/// `Some(message)` when `[mesh] disabled` excludes `model_id`, naming the exact entry that does
/// and the command that lifts it. The entry is either the full model id or its bare provider, and
/// the re-enable command has to name the same one or it would be a no-op.
pub fn disabled_refusal(model_id: &str, disabled: &[String]) -> Option<String> {
    if !is_model_disabled(model_id, disabled) {
        return None;
    }
    let entry = disabled
        .iter()
        .map(|d| d.trim())
        .find(|d| !d.is_empty() && is_model_disabled(model_id, &[d.to_string()]))
        .unwrap_or(model_id);
    let command = if entry == model_id {
        format!("forge models --enable {entry}")
    } else {
        format!("forge auth {entry} --enable")
    };
    Some(format!(
        "model '{model_id}' is disabled (`{entry}` is in [mesh] disabled); re-enable it with `{command}`"
    ))
}

/// Why a request to `model` must not be sent: the user switched it off, or no key is configured.
pub fn unsendable_reason(model: &str, disabled: &[String]) -> Option<String> {
    disabled_refusal(model, disabled).or_else(|| {
        let provider = crate::provider_of(model);
        (!crate::has_api_key(provider))
            .then(|| format!("model '{model}' has no API key configured for provider '{provider}'"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_matching_entry_and_the_command_that_lifts_it() {
        let list = vec!["openai".to_string(), "gemini::flash".to_string()];
        let by_provider = disabled_refusal("openai::gpt-5", &list).unwrap();
        assert!(
            by_provider.contains("`forge auth openai --enable`"),
            "{by_provider}"
        );
        let by_model = disabled_refusal("gemini::flash", &list).unwrap();
        assert!(
            by_model.contains("`forge models --enable gemini::flash`"),
            "{by_model}"
        );
        assert!(disabled_refusal("gemini::pro", &list).is_none());
    }
}
