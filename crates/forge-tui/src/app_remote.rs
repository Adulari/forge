//! Remote-control projections for the TUI state.

use super::*;
use crate::app::{mesh_pace_suffix, SubagentSnapshot};

mod snapshot;
pub use snapshot::{
    DiffFileSnapshot, DiffHunkSnapshot, DiffSnapshot, LiveTailRemote, RemoteSnapshot,
    TranscriptKind, WorkflowRemote, REMOTE_DIFF_MAX_FILES,
};

/// Rows of an open picker carried in one remote snapshot.
const PICKER_WINDOW: usize = 200;

impl App {
    /// Build a [`remote::Snapshot`]-shaped view of the live state, for the remote-control WS to
    /// broadcast. Plain fields only (no ratatui types), so `forge-tui` needn't depend on the
    /// remote module — the caller maps this into the snapshot type.
    pub fn remote_snapshot(&self) -> RemoteSnapshot {
        let (question_options, question_allow_other) = match &self.form {
            Some(form) => (form.question().options.clone(), form.question().allow_other),
            None => (Vec::new(), false),
        };
        RemoteSnapshot {
            busy: self.busy,
            done: self.done,
            last_stop_reason: self.last_stop_reason,
            temper: self.temper.clone(),
            effort: self.effort,
            tier: self.routing.as_ref().map(|r| r.tier.clone()),
            model: self
                .routing
                .as_ref()
                .map(|r| r.model.clone())
                .unwrap_or_else(|| "—".to_string()),
            cost_usd: self.cost_usd,
            context_tokens: self.context_tokens,
            context_limit: self.context_limit,
            streaming: streaming_tail(&self.streaming).to_string(),
            streaming_offset: streaming_offset(&self.streaming),
            activity: if self.busy && self.provider_outage.is_some() {
                "provider down — waiting".to_string()
            } else if self.busy {
                self.turn_phase_label().to_string()
            } else {
                String::new()
            },
            turn_started_at: if self.busy {
                self.turn_started_unix_ms
            } else {
                0
            },
            expert: self.expert_status.clone(),
            transcript: self
                .recent_transcript
                .iter()
                .map(|r| r.text.clone())
                .collect(),
            transcript_rows: self.recent_transcript.iter().cloned().collect(),
            transcript_total: self.transcript_total,
            tasks: self.tasks.clone(),
            // `log` is left empty — the remote wire type (`remote::SnapSubagent`) never reads
            // it, so cloning the real (unbounded-growing) log buffer here on every dirty/busy
            // frame would be pure waste. `ViewSnapshot` (the OTHER consumer of this same
            // `SubagentSnapshot` type, for session-resume persistence) still gets the real
            // values via its own construction path below. `id` IS cloned (v8.1): clients key
            // drill-ins on it.
            subagents: self
                .subagents
                .iter()
                .map(|r| SubagentSnapshot {
                    id: r.id.clone(),
                    agent: r.agent.clone(),
                    task: r.task.clone(),
                    model: r.model.clone(),
                    phase: r.phase.clone(),
                    last: r.last.clone(),
                    log: Vec::new(),
                    done: r.done,
                    ok: r.ok,
                    cost: r.cost,
                })
                // Workflow rows live in the dedicated view, not `subagents` — the phone still
                // wants to see them, so they ride along in the same wire shape, phase attached.
                .chain(self.workflow.rows.iter().map(|r| SubagentSnapshot {
                    id: r.id.clone(),
                    agent: r.agent.clone(),
                    task: r.task.clone(),
                    model: r.model.clone(),
                    phase: r.phase_idx.map(|i| self.workflow.phases[i].title.clone()),
                    last: r.last.clone(),
                    log: Vec::new(),
                    done: r.done,
                    ok: r.ok,
                    cost: r.cost,
                }))
                .collect(),
            workflow: self.workflow.exists().then(|| WorkflowRemote {
                active: self.workflow.active,
                name: self.workflow.name.clone(),
                phases: self
                    .workflow
                    .phases
                    .iter()
                    .map(|p| p.title.clone())
                    .collect(),
                logs: self
                    .workflow
                    .logs
                    .iter()
                    .rev()
                    .take(WORKFLOW_REMOTE_LOG_TAIL)
                    .rev()
                    .cloned()
                    .collect(),
                finished_ok: self.workflow.finished.as_ref().map(|(ok, _)| *ok),
                summary: self.workflow.finished.as_ref().map(|(_, s)| s.clone()),
            }),
            queued: self.queued.clone(),
            // A pending AskUserQuestion also arms `self.prompt` (the input-line hint text, e.g.
            // "type a number, or your own answer"), but on the wire `permission_prompt` means
            // "y/n permission gate" and the control page gives it precedence over `question`.
            // Projecting both wedged the remote: the page rendered Allow/Deny buttons for a
            // question that has no pending permission reply, so taps were silent no-ops and the
            // real options were unreachable. While a question is active, the prompt is its input
            // hint — never a permission gate — so suppress it here.
            permission_prompt: if self.form.is_some() {
                None
            } else {
                self.prompt.clone()
            },
            permission_suggestion: if self.form.is_some() || self.prompt.is_none() {
                None
            } else {
                self.interaction_ui.suggestion.clone()
            },
            project_suggestion: self
                .project_offer
                .suggestion()
                .filter(|_| !self.busy)
                .cloned(),
            question: self.question_prompt.clone(),
            question_options,
            question_allow_other,
            question_form: self.form.as_ref().map(|f| f.questions.clone()),
            question_index: self.form.as_ref().map_or(0, |f| f.current),
            diff: self.remote_diff(),
            plan: self.plan.clone(),
            suggested_prompt: self.suggested_prompt.clone(),
            live_tail: self.live_tail_remote(),
        }
    }

    /// The remote diff card (v7). While a permission prompt is armed and a write preview is
    /// pending, the card is that ONE proposed change (`pending: true` — review before Allow);
    /// otherwise it's everything that landed this turn. `None` when there's nothing to show.
    fn remote_diff(&self) -> Option<DiffSnapshot> {
        if self.prompt.is_some() {
            if let Some(d) = &self.pending_diff {
                return Some(DiffSnapshot {
                    pending: true,
                    files: vec![d.clone()],
                    skipped_files: 0,
                });
            }
        }
        if self.turn_diffs.is_empty() {
            return None;
        }
        Some(DiffSnapshot {
            pending: false,
            files: self.turn_diffs.clone(),
            skipped_files: self.turn_diffs_skipped,
        })
    }

    /// Record a landed file change for the remote diff card: latest edit per path wins, and the
    /// file list stays bounded ([`REMOTE_DIFF_MAX_FILES`]) — evictions fold into the "+N more
    /// files" count instead of disappearing silently.
    pub(crate) fn push_turn_diff(&mut self, d: DiffFileSnapshot) {
        self.turn_diffs.retain(|e| e.path != d.path);
        while self.turn_diffs.len() >= REMOTE_DIFF_MAX_FILES {
            self.turn_diffs.remove(0);
            self.turn_diffs_skipped += 1;
        }
        self.turn_diffs.push(d);
    }
}

/// The stable wire tag for a [`PickerKind`](crate::commands::PickerKind), used as
/// [`OverlaySnapshot::kind`]. Exhaustive on purpose: adding a picker variant without a wire tag
/// is a compile error, so every future picker is remote-drivable by adding exactly one arm here.
pub fn picker_kind_wire(kind: crate::commands::PickerKind) -> &'static str {
    use crate::commands::PickerKind as P;
    match kind {
        P::Sessions => "picker:sessions",
        P::Checkpoints => "picker:checkpoints",
        P::Tempers => "picker:tempers",
        P::AssayChoice => "picker:assay",
        P::Models => "picker:models",
        P::ResumeMode => "picker:resume_mode",
        P::CopyBlocks => "picker:copy_blocks",
        P::ModelPin => "picker:model_pin",
        P::ModelRung => "picker:model_rung",
        P::Duel => "picker:duel",
        P::RewindAction => "picker:rewind_action",
        P::ErrorReport => "picker:error_report",
        P::ControlTools => "picker:control_tools",
        P::Access => "picker:access",
        P::Turns => "picker:turns",
        P::Contract => "picker:contract",
    }
}

/// One row of a remotely-projected overlay ([`OverlaySnapshot::rows`]): an opaque `id` the remote
/// client echoes back (`OverlaySelect`), two display strings, the cursor flag, and an optional
/// group header (e.g. a workflow phase title).
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayRowSnapshot {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub selected: bool,
    pub group: Option<String>,
}

/// A plain-data projection of whichever modal overlay currently owns the keyboard — the command
/// palette, any [`Picker`](crate::commands::Picker) kind, the `@path` picker, the `/config`
/// wizard, or an informational overlay (`/usage`, `/mesh`, the workflow view). Produced by
/// [`App::remote_overlay`] and mapped into the remote-control wire type by the render loop, so a
/// browser can render + drive the exact surface the TUI shows. `None` when nothing modal is open.
///
/// `filter` is `Some` when the overlay has a type-to-filter query the client may replace
/// (`OverlayFilter`); `free_text` is true while the overlay is collecting a free-form value
/// (e.g. a `/config` field being edited); `body` carries pre-rendered text for overlays that are
/// informational rather than selectable.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlaySnapshot {
    /// A stable discriminator: `"command_center"`, `"palette"`, `"picker:<kind>"`,
    /// `"picker:at_path"`, `"config"`, `"overlay:usage"`, `"overlay:mesh"`,
    /// `"overlay:workflow"`, `"overlay:btw"`.
    pub kind: String,
    pub title: String,
    pub rows: Vec<OverlayRowSnapshot>,
    /// Cursor index into `rows` (server-authoritative).
    pub selected: usize,
    pub filter: Option<String>,
    pub free_text: bool,
    pub body: Option<String>,
}

impl App {
    /// Project the top-most open modal overlay for the remote-control wire (see
    /// [`OverlaySnapshot`]). Precedence mirrors the render loop's key routing, so the projection
    /// is always the surface a keystroke would actually reach: workflow view → `/config` editor →
    /// command center → palette → `/usage` → `/mesh` → `@path` picker → picker. The `/keys` configurator is
    /// exempt by design: it runs a blocking fullscreen loop on the host terminal (never App
    /// state), so there is nothing here to project — the remote drain notes it as host-only.
    pub fn remote_overlay(&self) -> Option<OverlaySnapshot> {
        if self.workflow.open {
            return Some(self.workflow_overlay());
        }
        if self.config_editor.open {
            return Some(self.config_overlay());
        }
        if self.command_center.open {
            return Some(self.command_center_overlay());
        }
        if self.palette.open {
            return Some(self.palette_overlay());
        }
        if self.usage_overlay.open {
            return Some(self.usage_overlay_snapshot());
        }
        if let Some(card) = &self.btw {
            return Some(OverlaySnapshot {
                kind: "overlay:btw".to_string(),
                title: "/btw".to_string(),
                rows: Vec::new(),
                selected: 0,
                filter: None,
                free_text: false,
                body: Some(Self::btw_overlay_body(card)),
            });
        }
        if self.mesh_overlay.open {
            return Some(self.mesh_overlay_snapshot());
        }
        if self.at_picker.open {
            return Some(self.at_picker_overlay());
        }
        if self.picker.open {
            return Some(self.picker_overlay());
        }
        None
    }

    /// Whether a framed modal currently covers part of the active viewport. The terminal driver
    /// uses this edge-triggered signal to invalidate Ratatui's diff buffer on open/close: native
    /// libraries can bypass Ratatui and write directly to the terminal, so a normal incremental
    /// draw would otherwise leave stale text visible beneath an overlay.
    pub(crate) fn modal_surface_open(&self) -> bool {
        self.command_center.open
            || self.palette.open
            || self.picker.open
            || self.at_picker.open
            || self.config_editor.open
            || self.usage_overlay.open
            || self.btw.is_some()
            || self.mesh_overlay.open
            || self.voice.is_some()
            || self.output_view.is_some()
    }

    fn command_center_overlay(&self) -> OverlaySnapshot {
        let rows = self
            .command_center
            .matches(&self.palette.extra)
            .into_iter()
            .enumerate()
            .map(|(i, entry)| OverlayRowSnapshot {
                id: entry.name.clone(),
                label: format!("/{}", entry.name),
                detail: entry.desc,
                selected: i == self.command_center.selected,
                group: Some(entry.category.to_string()),
            })
            .collect();
        OverlaySnapshot {
            kind: "command_center".to_string(),
            title: "command center".to_string(),
            rows,
            selected: self.command_center.selected,
            filter: Some(self.command_center.query.clone()),
            free_text: false,
            body: None,
        }
    }

    fn picker_overlay(&self) -> OverlaySnapshot {
        let kind = self
            .picker
            .kind
            .map(picker_kind_wire)
            .unwrap_or("picker:unknown");
        // A window around the selection, not every row: a session with thousands of checkpoints
        // would otherwise serialize all of them into every snapshot frame sent to the app.
        let matches = self.picker.matches();
        let total = matches.len();
        let start = self
            .picker
            .selected
            .saturating_sub(PICKER_WINDOW / 2)
            .min(total.saturating_sub(PICKER_WINDOW));
        let rows = matches
            .into_iter()
            .enumerate()
            .skip(start)
            .take(PICKER_WINDOW)
            .map(|(i, r)| OverlayRowSnapshot {
                id: r.id.clone(),
                label: r.title.clone(),
                detail: r.subtitle.clone(),
                selected: i == self.picker.selected,
                group: None,
            })
            .collect();
        OverlaySnapshot {
            kind: kind.to_string(),
            title: self.picker.heading.clone(),
            rows,
            selected: self.picker.selected - start.min(self.picker.selected),
            filter: Some(self.picker.query.clone()),
            free_text: false,
            body: (total > PICKER_WINDOW).then(|| {
                format!(
                    "showing {}-{} of {total}; type to filter",
                    start + 1,
                    (start + PICKER_WINDOW).min(total)
                )
            }),
        }
    }

    fn palette_overlay(&self) -> OverlaySnapshot {
        let rows = self
            .palette
            .matches()
            .into_iter()
            .enumerate()
            .map(|(i, e)| OverlayRowSnapshot {
                id: e.name.clone(),
                label: format!("/{}", e.name),
                detail: if e.usage.is_empty() {
                    e.desc.clone()
                } else {
                    format!("{} · {}", e.desc, e.usage)
                },
                selected: i == self.palette.selected,
                group: None,
            })
            .collect();
        OverlaySnapshot {
            kind: "palette".to_string(),
            title: "commands".to_string(),
            rows,
            selected: self.palette.selected,
            filter: Some(self.palette.query.clone()),
            free_text: false,
            body: None,
        }
    }

    fn at_picker_overlay(&self) -> OverlaySnapshot {
        let rows = self
            .at_picker
            .matches()
            .into_iter()
            .enumerate()
            .map(|(i, p)| OverlayRowSnapshot {
                id: p.clone(),
                label: format!("@{p}"),
                detail: String::new(),
                selected: i == self.at_picker.selected,
                group: None,
            })
            .collect();
        OverlaySnapshot {
            kind: "picker:at_path".to_string(),
            title: "mention a file".to_string(),
            rows,
            selected: self.at_picker.selected,
            filter: Some(self.at_picker.query.clone()),
            free_text: false,
            body: None,
        }
    }

    fn config_overlay(&self) -> OverlaySnapshot {
        let editing = self.config_editor.editing.as_ref();
        let matches = self.config_editor.matches();
        let rows = matches
            .iter()
            .enumerate()
            .map(|(i, &ri)| {
                let r = &self.config_editor.rows[ri];
                OverlayRowSnapshot {
                    id: r.path.clone(),
                    label: r.label.clone(),
                    detail: format!("{} = {} ({})", r.path, r.value, r.source),
                    selected: i == self.config_editor.selected,
                    group: Some(r.group.clone()),
                }
            })
            .collect();
        let scope = if self.config_editor.project_scope {
            "project"
        } else {
            "user"
        };
        let mut body = self.config_editor.status.clone();
        if let Some(buf) = editing {
            let path = self
                .config_editor
                .selected_row()
                .map(|r| r.path.clone())
                .unwrap_or_default();
            body = Some(format!("editing {path}: {buf}"));
        }
        OverlaySnapshot {
            kind: "config".to_string(),
            title: format!("settings — {scope} scope"),
            rows,
            selected: self.config_editor.selected,
            filter: Some(self.config_editor.filter.clone()),
            free_text: editing.is_some(),
            body,
        }
    }

    fn usage_overlay_snapshot(&self) -> OverlaySnapshot {
        let u = &self.usage_overlay;
        let mut body = String::new();
        if u.loading {
            body.push_str("loading subscription stats…\n\n");
        }
        body.push_str(&format!(
            "session: ${:.4} · {} in / {} out tokens\nmonth:   ${:.2}\n",
            u.session_usd, u.session_in, u.session_out, u.month_usd
        ));
        for (label, rows) in [
            ("last 5 hours", &u.by_model_5h),
            ("today", &u.by_model),
            ("this week", &u.by_model_week),
        ] {
            if rows.is_empty() {
                continue;
            }
            body.push_str(&format!("\n{label}:\n"));
            for (model, usd, tin, tout) in rows {
                body.push_str(&format!("  {model}  ${usd:.4}  {tin} in / {tout} out\n"));
            }
        }
        let caps: Vec<String> = [
            ("daily", u.daily_cap),
            ("weekly", u.weekly_cap),
            ("monthly", u.monthly_cap),
        ]
        .iter()
        .filter_map(|(l, c)| c.map(|v| format!("{l} ${v:.2}")))
        .collect();
        if !caps.is_empty() {
            body.push_str(&format!("\ncaps: {}\n", caps.join(" · ")));
        }
        for (label, pct) in [
            ("claude 5h", u.claude_5h_pct),
            ("claude weekly", u.claude_weekly_pct),
            ("codex 5h", u.codex_5h_pct),
            ("codex weekly", u.codex_weekly_pct),
            ("opencode go 5h", u.opencode_go_5h_pct),
            ("opencode go weekly", u.opencode_go_weekly_pct),
            ("opencode go monthly", u.opencode_go_monthly_pct),
        ] {
            if let Some(p) = pct {
                body.push_str(&format!("{label}: {p:.0}% used\n"));
            }
        }
        OverlaySnapshot {
            kind: "overlay:usage".to_string(),
            title: "usage".to_string(),
            rows: Vec::new(),
            selected: 0,
            filter: None,
            free_text: false,
            body: Some(body),
        }
    }

    fn mesh_overlay_snapshot(&self) -> OverlaySnapshot {
        let m = &self.mesh_overlay;
        let rows = m
            .candidates
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut badges = vec![c.cost_tag.clone()];
                if let Some(rung) = &c.effort {
                    badges.push(format!("⟨{rung}⟩"));
                }
                if c.frontier {
                    badges.push("frontier".to_string());
                }
                if !c.usable {
                    badges.push("unusable".to_string());
                }
                if c.selected {
                    badges.push("← routed pick".to_string());
                }
                OverlayRowSnapshot {
                    id: c.model.clone(),
                    label: format!("#{} {}", c.rank, c.model),
                    detail: format!("score {:.2} · {}", c.score, badges.join(" · ")),
                    selected: i == m.cursor,
                    group: None,
                }
            })
            .collect();
        let mut body = String::new();
        if m.loading {
            body.push_str("computing routing explanation…\n");
        } else {
            if !m.prompt.is_empty() {
                body.push_str(&format!("prompt: {}\n", m.prompt));
            }
            body.push_str(&format!(
                "classified: {} ({}) → routed: {}{}\nreasons: {}\nconserve: {}\npick: {}\n",
                m.classified,
                m.classifier,
                m.routed,
                if m.code_heavy { " · code-heavy" } else { "" },
                m.reasons,
                m.conserve_line,
                m.pick,
            ));
            if !m.fallbacks.is_empty() {
                body.push_str(&format!("fallbacks: {}\n", m.fallbacks.join(" → ")));
            }
            if !m.rationale.is_empty() {
                body.push_str(&format!("rationale: {}\n", m.rationale));
            }
            for q in &m.quota {
                let usage = q
                    .fraction
                    .map(|fraction| format!("{:.0}% used", fraction * 100.0))
                    .unwrap_or_else(|| "unknown".to_string());
                body.push_str(&format!(
                    "quota {}: {usage} ({} · {}){}\n",
                    q.provider,
                    q.plan,
                    q.status,
                    mesh_pace_suffix(q.projected_fraction_at_reset, q.exhaustion_warning),
                ));
            }
        }
        OverlaySnapshot {
            kind: "overlay:mesh".to_string(),
            title: "mesh — routing inspector".to_string(),
            rows,
            selected: m.cursor,
            filter: None,
            free_text: false,
            body: Some(body),
        }
    }

    fn workflow_overlay(&self) -> OverlaySnapshot {
        let w = &self.workflow;
        let rows = w
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let status = if !r.done {
                    "◐"
                } else if r.ok {
                    "✓"
                } else {
                    "✗"
                };
                OverlayRowSnapshot {
                    id: r.id.clone(),
                    label: format!("{status} {}", r.agent),
                    detail: format!("{} — {}", r.task, r.last),
                    selected: i == w.selected,
                    group: r.phase_idx.map(|p| w.phases[p].title.clone()),
                }
            })
            .collect();
        let title = match (&w.name, &w.finished) {
            (Some(n), None) => format!("workflow: {n} — running"),
            (Some(n), Some((ok, _))) => {
                format!(
                    "workflow: {n} — {}",
                    if *ok { "finished" } else { "failed" }
                )
            }
            (None, None) => "workflow — running".to_string(),
            (None, Some((ok, _))) => {
                format!("workflow — {}", if *ok { "finished" } else { "failed" })
            }
        };
        let mut body = String::new();
        if let Some((_, summary)) = &w.finished {
            body.push_str(summary);
            body.push('\n');
        }
        if !w.logs.is_empty() {
            body.push_str(&w.logs.join("\n"));
        }
        OverlaySnapshot {
            kind: "overlay:workflow".to_string(),
            title,
            rows,
            selected: w.selected,
            filter: None,
            free_text: false,
            body: (!body.is_empty()).then_some(body),
        }
    }
}

/// Longest in-flight partial line a remote frame carries. Every frame is a full snapshot, so an
/// unbounded newline-free reply would make wire cost per token grow with the reply's length.
const REMOTE_STREAMING_TAIL_BYTES: usize = 2048;

/// Where [`streaming_tail`] starts in the whole reply, in UTF-16 code units (what a JavaScript
/// client indexes strings by), so a client can keep the text before the window and append the
/// tail instead of watching the start of a long reply slide away.
fn streaming_offset(text: &str) -> u64 {
    let tail = streaming_tail(text);
    text[..text.len() - tail.len()].encode_utf16().count() as u64
}

fn streaming_tail(text: &str) -> &str {
    if text.len() <= REMOTE_STREAMING_TAIL_BYTES {
        return text;
    }
    let mut start = text.len() - REMOTE_STREAMING_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// How many trailing `log()` lines ride in each remote frame — enough for a live narration
/// feed without recloning the whole bounded buffer every broadcast.
const WORKFLOW_REMOTE_LOG_TAIL: usize = 30;

#[cfg(test)]
mod streaming_tail_tests {
    use super::*;

    #[test]
    fn a_long_partial_line_is_capped_on_a_char_boundary() {
        let long = "é".repeat(5000);
        let tail = streaming_tail(&long);
        assert!(tail.len() <= REMOTE_STREAMING_TAIL_BYTES);
        assert!(tail.chars().all(|c| c == 'é'));
        assert_eq!(streaming_tail("short"), "short");
        assert_eq!(streaming_offset("short"), 0);
        let wide = format!("é{}", "x".repeat(REMOTE_STREAMING_TAIL_BYTES));
        // "é" is two bytes but one UTF-16 unit; the tail starts right after it.
        assert_eq!(streaming_tail(&wide).len(), REMOTE_STREAMING_TAIL_BYTES);
        assert_eq!(streaming_offset(&wide), 1);
    }
}
