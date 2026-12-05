//! The TUI side of `/access`: a picker over provider keys, disabled providers and disabled models.
//!
//! Enter on a provider switches it off or on in `[mesh] disabled` (its keys stay stored), Enter on
//! a disabled model switches it back on, and Delete on a key row removes that one stored key. Rows
//! only ever carry masked `…abcd` suffixes.

use forge_tui::{PickerKind, PickerRow};

/// What the menu knows about one provider.
pub(crate) struct ProviderInfo {
    pub name: String,
    /// Masked suffixes of the keys Forge itself stores.
    pub stored: Vec<String>,
    /// A key comes from the environment, which this menu cannot remove.
    pub env_key: bool,
}

pub(crate) fn rows(providers: &[ProviderInfo], disabled: &[String]) -> Vec<PickerRow> {
    let mut rows = Vec::new();
    for provider in providers {
        let off = disabled.iter().any(|d| d.trim() == provider.name);
        if provider.stored.is_empty() && !provider.env_key && !off {
            continue;
        }
        let mut notes = Vec::new();
        if !provider.stored.is_empty() {
            notes.push(format!("{} stored key(s)", provider.stored.len()));
        }
        if provider.env_key {
            notes.push("key from environment".to_string());
        }
        rows.push(PickerRow {
            id: format!("provider:{}", provider.name),
            title: format!("{} {}", if off { "[off]" } else { "[on] " }, provider.name),
            subtitle: format!(
                "{}  Enter switches it {}",
                notes.join(", "),
                if off { "on" } else { "off" }
            ),
        });
        for suffix in &provider.stored {
            rows.push(PickerRow {
                id: format!("key:{}:{suffix}", provider.name),
                title: format!("        key {suffix}"),
                subtitle: "Delete removes this key only".to_string(),
            });
        }
    }
    for entry in disabled
        .iter()
        .map(|d| d.trim())
        .filter(|d| d.contains("::"))
    {
        rows.push(PickerRow {
            id: format!("model:{entry}"),
            title: format!("[off] {entry}"),
            subtitle: "disabled model  Enter switches it back on".to_string(),
        });
    }
    rows
}

fn gather() -> (Vec<ProviderInfo>, Vec<String>) {
    let providers = forge_config::known_key_providers()
        .map(|name| {
            let stored = forge_config::stored_api_key_fingerprints(name);
            let env_key = forge_config::api_key_fingerprints(name).len() > stored.len();
            ProviderInfo {
                name: name.to_string(),
                stored,
                env_key,
            }
        })
        .collect();
    let disabled = forge_config::load()
        .map(|c| c.mesh.disabled)
        .unwrap_or_default();
    (providers, disabled)
}

pub(crate) fn open(app: &mut forge_tui::App, keep: Option<&str>) {
    let (providers, disabled) = gather();
    show(app, rows(&providers, &disabled), keep);
}

/// Put `rows` on the picker, or close it when nothing is left: an empty menu must not leave the
/// rows (and the key) that were just removed on screen.
fn show(app: &mut forge_tui::App, rows: Vec<PickerRow>, keep: Option<&str>) {
    if rows.is_empty() {
        app.picker.close();
        app.note("access: no provider keys stored and nothing disabled (set a key with `forge auth <provider>`)");
        return;
    }
    let at = keep.and_then(|id| rows.iter().position(|r| r.id == id));
    app.picker.open_with(
        PickerKind::Access,
        "access - Enter on/off, Delete removes a key",
        rows,
    );
    if let Some(at) = at {
        app.picker.selected = at;
    }
}

fn toggle(app: &mut forge_tui::App, entry: &str, disabled: bool) {
    match forge_config::set_model_disabled(forge_config::ConfigScope::User, entry, disabled) {
        Ok(true) => {
            crate::cli::commands::models::invalidate_catalog_cache();
            app.note(&format!(
                "access: {entry} {} - new sessions and the next catalog refresh (Ctrl+R) pick it up{}",
                if disabled { "disabled" } else { "enabled" },
                if disabled {
                    "; keys untouched"
                } else {
                    ""
                }
            ));
        }
        Ok(false) => app.note(&format!(
            "access: {entry} is already {} in your user config (a project or env setting may differ)",
            if disabled { "disabled" } else { "enabled" }
        )),
        Err(error) => app.note(&format!("access: {error}")),
    }
}

pub(crate) fn accept(app: &mut forge_tui::App, row: &PickerRow) {
    if let Some(provider) = row.id.strip_prefix("provider:") {
        let off = forge_config::load()
            .map(|c| forge_config::is_model_disabled(&format!("{provider}::x"), &c.mesh.disabled))
            .unwrap_or(false);
        toggle(app, provider, !off);
    } else if let Some(model) = row.id.strip_prefix("model:") {
        toggle(app, model, false);
    } else {
        app.note("access: press Delete to remove this key");
        return;
    }
    open(app, Some(&row.id));
}

pub(crate) fn delete(app: &mut forge_tui::App, row: &PickerRow) {
    let Some((provider, suffix)) = row
        .id
        .strip_prefix("key:")
        .and_then(|rest| rest.split_once(':'))
    else {
        app.note("access: Delete removes a key row; Enter switches providers and models");
        return;
    };
    use forge_config::KeyRemoval;
    match forge_config::remove_api_key_by_suffix(provider, suffix) {
        Ok(KeyRemoval::Removed { remaining }) => {
            crate::cli::commands::models::invalidate_catalog_cache();
            app.note(&format!(
                "access: removed the {provider} key ending {suffix} ({remaining} left)"
            ));
        }
        Ok(KeyRemoval::NotFound) => app.note("access: that key is already gone"),
        Ok(KeyRemoval::Ambiguous { matches }) => app.note(&format!(
            "access: {matches} {provider} keys share that ending; use `forge auth {provider} --remove --key <longer suffix>`"
        )),
        Err(error) => app.note(&format!("access: {error}")),
    }
    open(app, Some(&format!("provider:{provider}")));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, stored: &[&str], env_key: bool) -> ProviderInfo {
        ProviderInfo {
            name: name.into(),
            stored: stored.iter().map(|s| s.to_string()).collect(),
            env_key,
        }
    }

    #[test]
    fn lists_state_keys_and_disabled_models_without_ever_showing_a_full_key() {
        let providers = vec![
            info("openai", &["…AAA1", "…BBB2"], false),
            info("gemini", &[], false),
            info("groq", &[], false),
            info("mistral", &[], true),
        ];
        let disabled = vec!["groq".to_string(), "gemini::flash".to_string()];
        let rows = rows(&providers, &disabled);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "provider:openai",
                "key:openai:…AAA1",
                "key:openai:…BBB2",
                "provider:groq",
                "provider:mistral",
                "model:gemini::flash"
            ]
        );
        assert!(rows[0].title.starts_with("[on]"));
        assert!(rows[3].title.starts_with("[off]"));
        assert!(rows[3].subtitle.contains("switches it on"));
        assert!(rows[4].subtitle.contains("environment"));
    }

    #[test]
    fn removing_the_last_row_closes_the_menu_instead_of_leaving_the_old_rows() {
        let mut app = forge_tui::App::default();
        let before = rows(&[info("openai", &["…AAA1"], false)], &[]);
        show(&mut app, before, None);
        assert_eq!(app.picker.kind, Some(PickerKind::Access));
        show(&mut app, rows(&[info("openai", &[], false)], &[]), None);
        assert_eq!(app.picker.kind, None, "nothing left to show");
    }
}
