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

/// Credential helpers the user configured globally or system-wide. The repository's own
/// `credential.helper` is an arbitrary command, so network commands reset the list and re-add
/// only these.
fn trusted_credential_helpers() -> Vec<String> {
    let mut found = Vec::new();
    for scope in ["--system", "--global"] {
        if let Ok(out) = Command::new("git")
            .args(["config", scope, "--get-all", "credential.helper"])
            .output()
        {
            found.extend(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::to_string),
            );
        }
    }
    found
}

/// `-c` arguments for a command that talks to a remote on behalf of a client.
pub fn network_config_args() -> Vec<String> {
    let mut args: Vec<String> = config_args(true).iter().map(|a| (*a).to_string()).collect();
    args.extend(["-c".into(), "credential.helper=".into()]);
    for helper in trusted_credential_helpers() {
        args.extend(["-c".into(), format!("credential.helper={helper}")]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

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
