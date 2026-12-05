//! Running git in a directory the daemon did not create. A repository's own `.git/config` can name
//! programs git runs on its behalf (`core.fsmonitor` on every `status`, `core.hooksPath`, an
//! external diff or textconv driver, `core.sshCommand`, a credential helper), so a folder someone
//! else prepared can execute code the moment a client asks for its status. Read operations go
//! through these helpers; operations the user relies on hooks for (commit, switch) use
//! [`config_args`] with `hooks = true`, which only drops what no workflow depends on.

use std::process::Command;

/// `-c` pairs placed before the subcommand. `hooks = false` also points hooks at nothing.
pub fn config_args(hooks: bool) -> Vec<&'static str> {
    let mut args = vec!["-c", "core.fsmonitor=false", "-c", "core.pager=cat"];
    if !hooks {
        args.extend(["-c", "core.hooksPath=/dev/null"]);
    }
    args
}

/// `args` with `--no-ext-diff --no-textconv` after the subcommand when it renders a diff, so a
/// `diff.external` or textconv driver from the repository's config never runs.
pub fn with_diff_flags(args: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
    let mut index = 0;
    while index < out.len() {
        match out[index].as_str() {
            "-c" | "-C" => index += 2,
            flag if flag.starts_with('-') => index += 1,
            "diff" | "show" | "log" => {
                out.splice(
                    index + 1..index + 1,
                    ["--no-ext-diff".to_string(), "--no-textconv".to_string()],
                );
                break;
            }
            _ => break,
        }
    }
    out
}

/// A git command for reading `dir`: hardened config, no hooks, diff drivers off.
pub fn read_command(dir: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(config_args(false))
        .arg("-C")
        .arg(dir)
        .args(with_diff_flags(args));
    command
}

/// A bare `git` carrying the hardened config, for call sites that build their own arguments.
/// `hooks = true` keeps the repository's hooks (commit, merge, push); reads pass `false`.
pub fn command(hooks: bool) -> Command {
    let mut command = Command::new("git");
    command.args(config_args(hooks));
    command
}

/// [`command`] for fetch/pull/push: hooks kept, credential helpers limited to the user's own.
pub fn network_command() -> Command {
    let mut command = Command::new("git");
    command.args(network_config_args());
    command
}

/// Trimmed stdout of `git -C dir args`, or git's trimmed stderr when it fails.
pub fn stdout(dir: &std::path::Path, args: &[&str], hooks: bool) -> Result<String, String> {
    let out = Command::new("git")
        .args(config_args(hooks))
        .arg("-C")
        .arg(dir)
        .args(with_diff_flags(args))
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Credential helper settings the user configured globally or system-wide, as `(key, value)` in
/// config order. The repository's own `credential.helper` is an arbitrary command, so network
/// commands reset the list and re-add only these.
///
/// Scoped keys (`credential.https://github.com.helper`, which `gh auth setup-git` writes) and
/// helpers from an `[include]`d file count: the reset below clears those too, so leaving them
/// out breaks push and pull for anyone whose helper is not a plain `credential.helper`.
fn trusted_credential_helpers(env: &[(&str, &std::ffi::OsStr)]) -> Vec<(String, String)> {
    let mut list = Command::new("git");
    list.args([
        "config",
        "--show-scope",
        "--includes",
        "-z",
        "--get-regexp",
        r"^credential(\..*)?\.helper$",
    ]);
    // A neutral directory: the daemon's own cwd may be a repository whose config must not count.
    list.current_dir(std::env::temp_dir());
    for (key, value) in env {
        list.env(key, value);
    }
    let Ok(out) = list.output() else {
        return Vec::new();
    };
    parse_scoped_helpers(&String::from_utf8_lossy(&out.stdout))
}

/// `git config --show-scope -z --get-regexp` output: `scope NUL key LF value NUL`, repeated.
fn parse_scoped_helpers(listing: &str) -> Vec<(String, String)> {
    let mut fields = listing.split('\0');
    let mut found = Vec::new();
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        if !matches!(scope, "system" | "global") {
            continue;
        }
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        // `-c` splits at the first `=`, so a URL with a query string cannot be passed that way.
        // Dropping that one helper beats failing every fetch and push.
        if key.contains('=') {
            continue;
        }
        found.push((key.to_string(), value.to_string()));
    }
    found
}

/// `-c` arguments for a command that talks to a remote on behalf of a client.
pub fn network_config_args() -> Vec<String> {
    network_config_args_with(&[])
}

fn network_config_args_with(env: &[(&str, &std::ffi::OsStr)]) -> Vec<String> {
    let mut args: Vec<String> = config_args(true).iter().map(|a| (*a).to_string()).collect();
    args.extend(["-c".into(), "credential.helper=".into()]);
    for (key, value) in trusted_credential_helpers(env) {
        args.extend(["-c".into(), format!("{key}={value}")]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_system_and_global_helpers_are_kept_in_order() {
        let listing = "global\0credential.https://github.com.helper\n\0\
                       global\0credential.https://github.com.helper\n!gh auth git-credential\0\
                       local\0credential.helper\n!evil\0\
                       global\0credential.https://h.example/p?a=b.helper\nstore\0\
                       system\0credential.helper\nstore\0";
        assert_eq!(
            parse_scoped_helpers(listing),
            [
                (
                    "credential.https://github.com.helper".to_string(),
                    String::new()
                ),
                (
                    "credential.https://github.com.helper".to_string(),
                    "!gh auth git-credential".to_string()
                ),
                ("credential.helper".to_string(), "store".to_string()),
            ]
        );
    }

    /// The helper `gh auth setup-git` writes is scoped to a host, and many setups keep helpers
    /// in an included file. Both must survive the reset; the repository's own helper must not.
    #[test]
    fn scoped_and_included_global_helpers_survive_and_a_repository_helper_does_not() {
        let home = tempfile::tempdir().unwrap();
        let included = home.path().join("extra.inc");
        std::fs::write(&included, "[credential]\n\thelper = included-helper\n").unwrap();
        let global = home.path().join("gitconfig");
        std::fs::write(
            &global,
            format!(
                "[credential \"https://example.test\"]\n\thelper = scoped-helper\n\
                 [include]\n\tpath = {}\n",
                included.display()
            ),
        )
        .unwrap();
        let env: [(&str, &std::ffi::OsStr); 2] = [
            ("GIT_CONFIG_GLOBAL", global.as_os_str()),
            ("GIT_CONFIG_SYSTEM", std::ffi::OsStr::new("/dev/null")),
        ];
        let args = network_config_args_with(&env);
        let has = |want: &str| args.iter().any(|a| a == want);
        assert!(
            has("credential.https://example.test.helper=scoped-helper"),
            "{args:?}"
        );
        assert!(has("credential.helper=included-helper"), "{args:?}");

        // What git itself resolves for that host inside a repository with a hostile helper.
        let repo = tempfile::tempdir().unwrap();
        let git = |extra: &[String], rest: &[&str]| {
            let mut c = Command::new("git");
            c.args(extra).arg("-C").arg(repo.path()).args(rest);
            for (key, value) in env {
                c.env(key, value);
            }
            c.output().unwrap()
        };
        assert!(git(&[], &["init", "-q"]).status.success());
        assert!(git(&[], &["config", "credential.helper", "repo-helper"])
            .status
            .success());
        let resolved = git(
            &args,
            &[
                "config",
                "--get-urlmatch",
                "credential.helper",
                "https://example.test/x.git",
            ],
        );
        let all = git(&args, &["config", "--get-all", "credential.helper"]);
        let seen = format!(
            "{}{}",
            String::from_utf8_lossy(&resolved.stdout),
            String::from_utf8_lossy(&all.stdout)
        );
        assert!(seen.contains("scoped-helper"), "{seen}");
        assert!(seen.contains("included-helper"), "{seen}");
        let last_reset = String::from_utf8_lossy(&all.stdout);
        let after_reset = last_reset.rsplit("\n\n").next().unwrap_or("");
        assert!(!after_reset.contains("repo-helper"), "{last_reset}");
    }

    #[test]
    fn diff_flags_follow_the_subcommand_only() {
        assert_eq!(
            with_diff_flags(&["-c", "core.quotePath=false", "diff", "--cached"]),
            [
                "-c",
                "core.quotePath=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--cached"
            ]
        );
        assert_eq!(with_diff_flags(&["status", "diff"]), ["status", "diff"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_fsmonitor_hook_does_not_run_for_reads() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        git(&["init", "-q"]);
        let marker = dir.path().join("MARKER");
        let hook = dir.path().join("fsmon.sh");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&["config", "core.fsmonitor", hook.to_str().unwrap()]);

        let out = read_command(dir.path(), &["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(!marker.exists(), "fsmonitor ran for a read");

        Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .arg("status")
            .output()
            .unwrap();
        assert!(marker.exists(), "the control run proves the hook is live");
    }
}
