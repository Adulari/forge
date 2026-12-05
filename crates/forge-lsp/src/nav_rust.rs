//! Rust navigation policy: rust-analyzer runs build scripts and proc-macros, so it only starts
//! for a trusted project, and it is given a bounded wait while it indexes.

use std::path::Path;

pub(crate) const INDEXING_MSG: &str =
    "rust-analyzer is still indexing this project; try again in a few seconds";
pub(crate) const MISSING_MSG: &str =
    "rust-analyzer is not on PATH (install it with `rustup component add rust-analyzer`)";
pub(crate) const UNSUPPORTED_MSG: &str = "only Python and Rust files are supported";

pub(crate) fn untrusted_msg(root: &Path) -> String {
    format!(
        "{} is not a trusted project, so rust-analyzer (which runs build scripts and proc-macros) \
         was not started; run `forge trust` there to enable Rust navigation",
        root.display()
    )
}

/// Whether a language server for `lang` may be started for the project at `root`.
pub(crate) fn gate(lang: &str, root: &Path, trusted: impl Fn(&Path) -> bool) -> Result<(), String> {
    if lang == "rust" && !trusted(root) {
        return Err(untrusted_msg(root));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_needs_trust_and_python_does_not() {
        let root = Path::new("/w/proj");
        assert!(gate("python", root, |_| false).is_ok());
        assert!(gate("rust", root, |_| true).is_ok());
        let msg = gate("rust", root, |_| false).unwrap_err();
        assert!(
            msg.contains("/w/proj") && msg.contains("forge trust"),
            "{msg}"
        );
    }

    #[test]
    fn messages_name_the_remedy() {
        assert!(MISSING_MSG.contains("rust-analyzer") && MISSING_MSG.contains("PATH"));
        assert!(INDEXING_MSG.contains("indexing") && INDEXING_MSG.contains("try again"));
        assert!(UNSUPPORTED_MSG.contains("Rust"));
    }

    /// Needs a working rust-analyzer; skips (passes) when there is none.
    #[tokio::test]
    #[serial_test::serial]
    async fn live_rust_analyzer_resolves_a_definition_in_a_fixture_crate() {
        use crate::nav::{NavFailure, NavOp, NavPayload, NavRequest};
        use crate::registry::which;

        let usable = which("rust-analyzer").is_some()
            && std::process::Command::new("rust-analyzer")
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success());
        if !usable {
            eprintln!("skipped: rust-analyzer is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().canonicalize().unwrap();
        std::fs::create_dir(ws.join("src")).unwrap();
        std::fs::write(
            ws.join("Cargo.toml"),
            "[package]\nname = \"navfixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let file = ws.join("src/lib.rs");
        std::fs::write(
            &file,
            "pub fn helper() -> u32 {\n    1\n}\n\npub fn caller() -> u32 {\n    helper()\n}\n",
        )
        .unwrap();
        let registry = crate::LspRegistry::from_config_nav(&forge_config::LspConfig::default());
        let ask = || async {
            registry
                .navigate(&NavRequest {
                    op: NavOp::Definition,
                    path: &file,
                    workspace: &ws,
                    line: 6,
                    symbol: "helper",
                    occurrence: 1,
                })
                .await
        };

        std::env::remove_var(forge_config::project_trust::TRUST_ENV);
        let refused = ask().await.unwrap_err();
        assert!(
            matches!(&refused, NavFailure::Unavailable(m) if m.contains("forge trust")),
            "{refused:?}"
        );

        std::env::set_var(forge_config::project_trust::TRUST_ENV, "1");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let found = loop {
            match ask().await {
                Ok(result) => break result,
                Err(NavFailure::Unavailable(m)) if m.contains("indexing") => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "never finished indexing"
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Err(other) => panic!("{other:?}"),
            }
        };
        std::env::remove_var(forge_config::project_trust::TRUST_ENV);
        let NavPayload::Locations(locations) = found.payload else {
            panic!("expected locations")
        };
        assert_eq!(locations[0].line, 1, "{locations:?}");
    }
}
