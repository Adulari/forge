//! Raw-argument parsing for slash commands whose arg strings carry flags: `/assay` scopes and
//! the `/loop`/`/goal` autonomy options. Split from `commands.rs` so the command registry file
//! stays within its architecture-size budget.

use crate::commands::{CommandAction, GoalControl};

/// Extract a comma-separated lens list from `--flag <value>` in a raw arg string.
/// `/assay --only dead-weight,unsafe` → `extract_flag(arg, "--only")` → `["dead-weight", "unsafe"]`
pub(crate) fn extract_flag(arg: &str, flag: &str) -> Vec<String> {
    let tokens: Vec<&str> = arg.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        if *tok == flag {
            if let Some(val) = tokens.get(i + 1) {
                if !val.starts_with('-') {
                    return val
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
        }
    }
    Vec::new()
}

/// Check whether a boolean flag (no value) is present in `arg`.
pub(crate) fn has_flag(arg: &str, flag: &str) -> bool {
    arg.split_whitespace().any(|t| t == flag)
}

/// `/assay [--diff|--branch <b>|--since <ref>|<path>] [--only <lens,…>] [--skip <lens,…>]`
pub(crate) fn assay_action(arg: &str) -> CommandAction {
    let only = extract_flag(arg, "--only");
    let skip = extract_flag(arg, "--skip");
    // Scope: --diff, --branch <b>, --since <ref>, a path, or empty (full repo).
    let scope = if has_flag(arg, "--diff") {
        "--diff".to_string()
    } else if let Some(b) = extract_flag(arg, "--branch").into_iter().next() {
        format!("--branch {b}")
    } else if let Some(r) = extract_flag(arg, "--since").into_iter().next() {
        format!("--since {r}")
    } else {
        // Remaining tokens that aren't flags → treat as path.
        arg.split_whitespace()
            .filter(|t| !t.starts_with("--"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    CommandAction::Assay { only, skip, scope }
}

/// `/mcp [server]` lists; `/mcp reconnect [server]` reconnects (every server when none is named).
pub(crate) fn mcp_action(arg: String) -> CommandAction {
    let mut words = arg.split_whitespace();
    match words.next() {
        Some("reconnect") => CommandAction::McpReconnect(words.next().map(str::to_string)),
        Some(_) => CommandAction::Mcp(Some(arg)),
        None => CommandAction::Mcp(None),
    }
}

/// `/goal <objective> [--gate "<cmd>"]... [--max-tokens N] [--max-minutes N] [--budget <spec>]`
pub(crate) fn goal_action(arg: &str) -> CommandAction {
    if let Some(control) = goal_control(arg) {
        return CommandAction::GoalControl(control);
    }
    let (arg, budget) = match take_budget(arg) {
        Ok(taken) => taken,
        Err(why) => {
            return CommandAction::Unknown(format!("/goal {arg} ({why}; nothing was started)"))
        }
    };
    let (arg, contract) = take_flag(&arg, "--contract");
    let Ok((objective, gates, max_tokens, max_minutes)) = parse_autonomy_options(&arg) else {
        return bad_budget("/goal", &arg);
    };
    CommandAction::Goal {
        objective,
        gates,
        max_tokens,
        max_minutes,
        budget,
        contract,
    }
}

/// Remove a bare whole-word `flag` from a goal's arguments. A plain whitespace scan, like
/// [`take_budget`]: a quoted gate command that happens to contain the word is not a flag, because
/// only an unquoted token equal to the flag counts.
fn take_flag(arg: &str, flag: &str) -> (String, bool) {
    if !arg.contains(flag) {
        return (arg.to_string(), false);
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut found = false;
    let mut quote: Option<char> = None;
    let mut word_start: Option<usize> = None;
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (i, c) in arg.char_indices() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None if c == '"' => {
                quote = Some(c);
                word_start.get_or_insert(i);
            }
            None if c.is_whitespace() => {
                if let Some(st) = word_start.take() {
                    spans.push((st, i));
                }
            }
            None => {
                word_start.get_or_insert(i);
            }
        }
    }
    if let Some(st) = word_start {
        spans.push((st, arg.len()));
    }
    let mut cursor = 0;
    for (st, en) in spans {
        if &arg[st..en] == flag {
            kept.push(&arg[cursor..st]);
            cursor = en;
            found = true;
        }
    }
    kept.push(&arg[cursor..]);
    if !found {
        return (arg.to_string(), false);
    }
    let joined: String = kept.concat();
    (
        joined.split_whitespace().collect::<Vec<_>>().join(" "),
        true,
    )
}

/// Pull `--budget <spec>` out of a goal's arguments, validating the spec. Without the flag the
/// text comes back untouched.
fn take_budget(arg: &str) -> Result<(String, Option<String>), String> {
    if !arg.contains("--budget") {
        return Ok((arg.to_string(), None));
    }
    // A plain whitespace scan, not shell parsing: an apostrophe elsewhere in the objective
    // ("fix the user's login bug") must not hide the flag.
    let mut words: Vec<(usize, &str)> = Vec::new();
    let mut start = None;
    for (i, c) in arg.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(st)) => {
                words.push((st, &arg[st..i]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(st) = start {
        words.push((st, &arg[st..]));
    }
    let Some(at) = words.iter().position(|(_, w)| *w == "--budget") else {
        return Ok((arg.to_string(), None));
    };
    let (_, spec) = words.get(at + 1).copied().ok_or_else(|| {
        "--budget needs a value: claude:20%w, codex:15%w, claude:30%5h or $5".to_string()
    })?;
    forge_types::goal_envelope::EnvelopeSpec::parse(spec, None)?;
    let from = words[at].0;
    let to = words[at + 1].0 + spec.len();
    let rest = format!("{} {}", arg[..from].trim_end(), arg[to..].trim_start());
    Ok((rest.trim().to_string(), Some(spec.to_string())))
}

/// The steering verbs are whole-word matches, so a goal that merely starts with one of them
/// ("pause the nightly job") is still a goal; `edit` needs text after it.
fn goal_control(arg: &str) -> Option<GoalControl> {
    let arg = arg.trim();
    match arg.to_ascii_lowercase().as_str() {
        "pause" => return Some(GoalControl::Pause),
        "resume" => return Some(GoalControl::Resume),
        "clear" => return Some(GoalControl::Clear),
        "status" => return Some(GoalControl::Status),
        _ => {}
    }
    let (verb, rest) = arg.split_once(char::is_whitespace)?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    if verb.eq_ignore_ascii_case("edit") {
        Some(GoalControl::Edit(rest.to_string()))
    } else if verb.eq_ignore_ascii_case("budget")
        && forge_types::goal_envelope::EnvelopeSpec::parse(rest, Some("claude")).is_ok()
    {
        Some(GoalControl::Budget(rest.to_string()))
    } else {
        None
    }
}

/// `/loop <task> [--gate "<cmd>"]... [--max-tokens N] [--max-minutes N]`, or Claude Code's
/// `/loop <N>[smhd] <prompt>`, which is `/heartbeat every <N>[smhd] <prompt>`.
pub(crate) fn loop_action(arg: &str) -> CommandAction {
    if let Some((interval, prompt)) = leading_interval(arg) {
        return CommandAction::Heartbeat(crate::heartbeat_args::HeartbeatAction::Every {
            interval: interval.to_string(),
            prompt: prompt.to_string(),
        });
    }
    let Ok((prompt, gates, max_tokens, max_minutes)) = parse_autonomy_options(arg) else {
        return bad_budget("/loop", arg);
    };
    CommandAction::Loop {
        prompt,
        gates,
        max_tokens,
        max_minutes,
    }
}

fn leading_interval(arg: &str) -> Option<(&str, &str)> {
    let (first, rest) = arg.trim_start().split_once(char::is_whitespace)?;
    let (digits, unit) = first.split_at(first.len().checked_sub(1)?);
    let valid = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && matches!(unit, "s" | "m" | "h" | "d");
    let rest = rest.trim();
    (valid && !rest.is_empty()).then_some((first, rest))
}

/// Parse the `/loop`/`/goal`-shared autonomous-gate/budget options out of a raw arg string:
/// `[--gate "<cmd>"]... [--max-tokens N] [--max-minutes N] <prompt>` in any order, returning
/// `(prompt, gates, max_tokens, max_minutes)`. `--gate` is repeatable; its value is quote-aware
/// (via `shell_words`) so a gate command containing spaces survives (`--gate "cargo test"`).
///
/// The common bare case (no option flags at all) returns `arg` completely untouched — no
/// tokenizing, no re-joining — so `/loop <task>`/`/goal <objective>` keep their exact prior
/// behavior (whitespace and all) for backward compatibility. Malformed quoting in the slow path
/// (unbalanced `"`) falls back the same way rather than erroring.
fn bad_budget(cmd: &str, arg: &str) -> CommandAction {
    CommandAction::Unknown(format!(
        "{cmd} {arg} (--max-tokens and --max-minutes need a whole number; nothing was started)"
    ))
}

type AutonomyOptions = (String, Vec<String>, Option<u64>, Option<u64>);

fn parse_autonomy_options(arg: &str) -> Result<AutonomyOptions, ()> {
    let has_options =
        arg.contains("--gate") || arg.contains("--max-tokens") || arg.contains("--max-minutes");
    if !has_options {
        return Ok((arg.to_string(), Vec::new(), None, None));
    }
    let Ok(tokens) = shell_words::split(arg) else {
        return Ok((arg.to_string(), Vec::new(), None, None));
    };
    let mut gates = Vec::new();
    let mut max_tokens = None;
    let mut max_minutes = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "--gate" if i + 1 < tokens.len() => {
                gates.push(tokens[i + 1].clone());
                i += 2;
            }
            "--max-tokens" if i + 1 < tokens.len() => {
                max_tokens = Some(tokens[i + 1].parse().map_err(|_| ())?);
                i += 2;
            }
            "--max-minutes" if i + 1 < tokens.len() => {
                max_minutes = Some(tokens[i + 1].parse().map_err(|_| ())?);
                i += 2;
            }
            _ => {
                rest.push(tokens[i].clone());
                i += 1;
            }
        }
    }
    Ok((rest.join(" "), gates, max_tokens, max_minutes))
}
