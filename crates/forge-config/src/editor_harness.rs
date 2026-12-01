pub(crate) fn group_and_label(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        "harness.completion_contract" => Some(("Behaviour", "Completion contract")),
        "harness.stop_retries" => Some(("Behaviour", "Stop retries")),
        "harness.thinking_loop_breaker" => Some(("Behaviour", "Thinking-loop breaker")),
        "harness.repeat_interrupt" => Some(("Behaviour", "Repeat-call interrupt")),
        "harness.stream_silence_retry" => Some(("Behaviour", "Stream-silence retry")),
        "harness.wait_job" => Some(("Behaviour", "Wait for background job")),
        "harness.append_only_prefix" => Some(("Behaviour", "Append-only prompt prefix")),
        "harness.cache_monitor" => Some(("Behaviour", "Prompt-cache break warnings")),
        "harness.compaction_summary_cap" => Some(("Behaviour", "16k compaction summary")),
        "harness.edit_mode" => Some(("Behaviour", "File edit mode")),
        "harness.family_profiles" => Some(("Behaviour", "Model-family profiles")),
        "harness.eval_kernel" => Some(("Behaviour", "Persistent Python kernel")),
        "harness.lsp_nav" => Some(("Behaviour", "LSP navigation tool")),
        "harness.subagent_output_schema" => Some(("Behaviour", "Subagent output schemas")),
        "harness.scouts" => Some(("Behaviour", "Scouts")),
        "harness.mid_intent_redrive" => Some(("Behaviour", "Re-drive announced steps")),
        "harness.task_tool" => Some(("Behaviour", "Task-list tool")),
        "harness.task_nudges" => Some(("Behaviour", "Task-list nudges")),
        "harness.advisor.enabled" => Some(("Behaviour", "Advisor review")),
        "harness.advisor.model" => Some(("Behaviour", "Advisor model")),
        "harness.advisor.timeout_secs" => Some(("Behaviour", "Advisor timeout")),
        "harness.expert.model" => Some(("Behaviour", "Expert model")),
        "harness.expert.max_consults_per_turn" => Some(("Behaviour", "Expert consults per turn")),
        "harness.expert.budget" => Some(("Behaviour", "Expert budget")),
        "harness.expert.timeout_secs" => Some(("Behaviour", "Expert timeout")),
        "harness.expert.triggers.stall" => Some(("Behaviour", "Expert on stalls")),
        "harness.expert.triggers.done" => Some(("Behaviour", "Expert at DONE")),
        "harness.expert.triggers.tool" => Some(("Behaviour", "Expert on request")),
        "harness.expert.answer_questions" => Some(("Behaviour", "Expert answers questions")),
        "harness.expert.answer_after_secs" => Some(("Behaviour", "Expert answers after")),
        "tui.session_strip" => Some(("Interface", "Session strip")),
        "tui.sidebar" => Some(("Interface", "Sidebar")),
        "anywhere.allow_ship_over_relay" => Some(("Anywhere", "Ship over Anywhere")),
        "pr_watch.queue" => Some(("PR Watch", "Merge queue")),
        "pr_watch.shared_queue" => Some(("PR Watch", "Shared merge queue")),
        "pr_watch.review_on_error" => Some(("PR Watch", "Merge when the review fails")),
        "mesh.headless_outage_wait" => Some(("Mesh & Cost", "Headless runs wait out outages")),
        _ => None,
    }
}

pub(crate) fn options(path: &str) -> Option<Vec<&'static str>> {
    Some(match path {
        "harness.scouts" => vec!["off", "tool", "auto"],
        "harness.expert.answer_questions" => vec!["off", "unattended"],
        "pr_watch.review_on_error" => vec!["allow", "block"],
        _ => return None,
    })
}

pub(crate) fn help(path: &str) -> Option<&'static str> {
    Some(match path {
        "tui.session_strip" => "A one-row strip above the chat listing the daemon's other sessions: a spinner for busy, a dot for waiting on you. Alt+1-9 switches to one. /strip flips it.",
        "tui.sidebar" => "A right sidebar on terminals 120 or more columns wide: context gauge, spend, MCP health, tasks and the branch. Ctrl+B or /sidebar flips it.",
        "harness.completion_contract" => "Append a short completion contract to the end of the system prompt: do not yield while actionable work remains, smoke-run before yielding, no stubs. Default off.",
        "harness.stop_retries" => "Continue up to 3 times when a reply announces a next step but makes no tool call, and retry empty or text-only tool-call replies up to 3 times before benching. A user-pinned model is never benched for one empty reply. Wins over harness_profile = minimal. Default off.",
        "harness.thinking_loop_breaker" => "When consecutive tool-free replies keep restating the same plan, inject 'Act, don't re-plan: make the next tool call.' Wins over harness_profile = minimal. Default off.",
        "harness.edit_mode" => "How the model edits existing files. replace: edit_file and multi_edit with exact old/new text. hashline: read_file tags each line with its number under a per-file tag and edit_file takes line anchors plus that tag, which fails with the current lines if the file changed. Suits models that often miss exact matches. Default replace.",
        "harness.family_profiles" => "Apply tuned defaults per model family (Kimi, DeepSeek and so on): loop flags you have not set yourself, a short prompt delta and reasoning handling. A flag you set explicitly always wins. Default off.",
        "harness.repeat_interrupt" => "After 5 identical consecutive tool calls with identical results, tell the model not to repeat that call and to change approach; the progress ledger's cycle stop moves two repeats later. Wins over harness_profile = minimal. Default off.",
        "harness.stream_silence_retry" => "Abort a model stream that has been silent for 4 minutes (raises the idle window to 240s if it is shorter) and retry the same model up to twice before failing over. Any stream event, reasoning included, counts as activity, so long reasoning is never cut. Default off.",
        "harness.wait_job" => "Add a wait action to shell_job: block up to N seconds for a background job and return its exit code and the tail of its log, so the model waits instead of polling. Default off.",
        "harness.append_only_prefix" => "Keep the cached prompt prefix append-only: the task-list snapshot moves out of the pinned session context (which sits before the whole transcript) into a note appended when the list changes, so a changed list no longer re-bills the conversation. Default off.",
        "harness.cache_monitor" => "Warn immediately, with the cause, when a request breaks the provider prompt cache: the tool list changed or an already-sent message was rewritten. Without it the warning needs two rewrites in a row. Default off.",
        "harness.compaction_summary_cap" => "Cap a compaction summary at 16k tokens (Factory Droid's budget) instead of 20k. Default off.",
        "harness.eval_kernel" => "Advertise a `python` tool: a persistent per-session Python kernel. Runs code with shell-level permissions. Applies to new sessions. Default off.",
        "harness.lsp_nav" => "Add a deferred read-only lsp tool (definition, hover, references; Python via ty/pyright). Library definitions come back with source inline. Default off.",
        "harness.subagent_output_schema" => "Let the parent request a JSON-schema result from spawn_agents children; validated with up to 2 retries.",
        "harness.scouts" => "The scout tool: a throwaway read-only agent on the cheap tier reads the code for a question and hands back a short cited brief, so the exploration never enters the working transcript. auto: tell the model to scout first when a task needs orientation. tool: offer it, the model decides. off: no scout. Experimental; default off.",
        "harness.mid_intent_redrive" => "When a reply announces its next step (\"Now let me check...\") but makes no tool call, send it back to do it, up to a few times, instead of taking the reply as the answer. Off takes such a reply as final. Default on.",
        "harness.task_tool" => "Give the model the update_tasks task-list tool. Off removes the tool, its mention in the system prompt and its run_code binding, so the model works without a list. One arm of the task-list A/B; the default will be set by its result. Default on.",
        "harness.task_nudges" => "Whether open tasks push the model onward: the continue re-drive when it signs off with tasks open, the stale-task escalation and question, the turn-start list note. Type true or false; empty keeps the built-in behaviour (on). One arm of the task-list A/B; the default will be set by its result.",
        "harness.advisor.enabled" => "Before a turn that changed something finishes, a second model reads the work once and can send it back once with up to 4 notes. Skipped for CLI bridges and subscription models. Default off.",
        "harness.advisor.model" => "Model that reviews. Empty uses the model driving the turn. A Claude Sonnet-class model is the recommended setting; small models truncated on large transcripts in the replay.",
        "harness.expert.model" => "Stronger model to ask when a turn stalls, at DONE and on request, as provider::model (for example codex-oauth::gpt-5.6-sol). A subscription model (codex-oauth, codex-cli, claude-cli) also needs a budget. Empty means no expert.",
        "harness.expert.max_consults_per_turn" => "Consults one turn may spend across stall, DONE and on-request (default 2).",
        "harness.expert.budget" => "Spend cap for the expert: codex:5%w (5% of the ChatGPT week), claude:10%5h, or $2 for an API model. A codex model takes a codex slice and a claude-cli model a claude one; an API model takes dollars or nothing. Required for a subscription expert; consults stop once it is spent.",
        "harness.expert.timeout_secs" => "Seconds before an expert call is abandoned and the turn goes on without it (default 120).",
        "harness.expert.triggers.stall" => "Consult the expert before Forge nudges or stops a turn that is going in circles.",
        "harness.expert.triggers.done" => "Send the DONE review to the expert instead of the advisor model.",
        "harness.expert.triggers.tool" => "Let the model call consult_expert with a question of its own.",
        "harness.expert.answer_questions" => "off: an ask_user question waits for you. unattended: when nobody is attached and the question has waited the grace period, the expert answers it and says so in the transcript and a push. Never for permission prompts or questions about secrets, money or destructive actions. Needs an expert model. Default off.",
        "harness.expert.answer_after_secs" => "Seconds a question waits, still unattended, before the expert answers it (default 300). An answer from you first always wins.",
        "harness.advisor.timeout_secs" => "Seconds before an advisor call is abandoned and the turn finishes as it would have (default 120).",
        "pr_watch.queue" => "Land merge-mode PRs one at a time per repository through the merge queue, each tested against the main the previous one produced. Off merges each PR on its own. Default on.",
        "pr_watch.shared_queue" => "Let every daemon that watches PRs of the same GitHub repository take turns landing: the one landing holds a lease (a ref under refs/forge/merge-queue/ in that repository, renewed every minute, stale after ten) and the others hold their queue heads and show who is landing. If GitHub refuses the lease the daemon lands on its own with a warning. Needs the merge queue on. Default on.",
        "pr_watch.review_on_error" => "What a reviewer failure does to a PR about to merge. allow: merge anyway and note it. block: do not merge, retry the review, and block the PR after 3 failures on one head. Default allow.",
        "mesh.headless_outage_wait" => "Let a headless forge run wait out a provider outage (up to the outage wait, 8 hours) like chat and the daemon do. Off, it fails fast with end reason provider_down. forge run --wait-for-outage opts one run in. Default off.",
        "anywhere.allow_ship_over_relay" => "Let your paired phone ship while you are away: commit a session's files, push the branch (never forced), open or reuse the PR and queue it for merge, through the Anywhere relay. Off by default because it commits and pushes in your repositories without you at this machine. Switch it on from this machine only; the relay cannot change it.",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::help;

    #[test]
    fn the_expert_model_and_budget_help_show_the_spelling_to_type() {
        let model = help("harness.expert.model").unwrap();
        assert!(model.contains("provider::model"), "{model}");
        assert!(model.contains("codex-oauth::gpt-5.6-sol"), "{model}");
        let budget = help("harness.expert.budget").unwrap();
        for spelling in ["codex:5%w", "claude:10%5h", "$2"] {
            assert!(budget.contains(spelling), "{budget}");
        }
        assert!(budget.contains("API model"), "{budget}");
    }

    #[test]
    fn ship_over_relay_is_an_off_by_default_setting_in_the_config_editor() {
        let descriptor = crate::config_descriptors()
            .into_iter()
            .find(|d| d.path == "anywhere.allow_ship_over_relay")
            .expect("descriptor");
        assert_eq!(descriptor.group, "Anywhere");
        assert_eq!(descriptor.label, "Ship over Anywhere");
        assert_eq!(descriptor.default.display(), "false");
        assert!(help("anywhere.allow_ship_over_relay")
            .unwrap()
            .contains("never forced"));
    }
}
