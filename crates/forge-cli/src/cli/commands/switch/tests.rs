use std::io::Write;
use std::path::{Path, PathBuf};

use forge_store::{ExportRow, Store};
use forge_types::{Role, ToolCall, Visibility};
use serde_json::{json, Value};

use super::export::{build_entries, cc_tool_id, ExportContext};
use super::sync::{export_to_claude_in, mirror_from_claude, Mirrored};
use super::*;

const CWD: &str = "/work/proj";

fn ctx() -> ExportContext<'static> {
    ExportContext {
        cc_session_id: "sess",
        cwd: CWD,
        version: "9.9.9",
        git_branch: Some("main"),
        floor_ms: 0,
    }
}

fn row(seq: i64, role: Role, content: &str) -> ExportRow {
    ExportRow {
        seq,
        role,
        content: content.into(),
        model: None,
        tool_calls: vec![],
        tool_call_id: None,
        visibility: Visibility::Llm,
        nudge: false,
        active: true,
        created_at: 1_700_000_000 + seq,
    }
}

fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        args,
    }
}

fn assistant_with(seq: i64, text: &str, calls: Vec<ToolCall>) -> ExportRow {
    ExportRow {
        tool_calls: calls,
        model: Some("claude-cli::claude-haiku-5-5".into()),
        ..row(seq, Role::Assistant, text)
    }
}

fn tool_row(seq: i64, id: &str, content: &str) -> ExportRow {
    ExportRow {
        tool_call_id: Some(id.into()),
        ..row(seq, Role::Tool, content)
    }
}

fn parse(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn chain(entries: &[Value]) -> Vec<&Value> {
    entries.iter().filter(|e| e["uuid"].is_string()).collect()
}

#[test]
fn a_fixture_session_serializes_to_a_valid_claude_code_chain() {
    let long = "toolu_01ABCDEFGHIJKLMNOP";
    let rows = vec![
        row(0, Role::User, "build it"),
        row(1, Role::System, "[time] now"),
        ExportRow {
            nudge: true,
            ..row(2, Role::User, "keep going")
        },
        ExportRow {
            visibility: Visibility::UiOnly,
            ..row(3, Role::Assistant, "display copy")
        },
        assistant_with(
            4,
            "Running two things.",
            vec![
                call(
                    "call_0",
                    "shell",
                    json!({"command": "ls", "timeout_secs": 4}),
                ),
                call("weird id/1", "read_file", json!({"path": "/etc/hostname"})),
                call("x", "spawn_agents", json!({})),
                call(long, "Bash", json!({"command": "pwd"})),
            ],
        ),
        tool_row(5, "call_0", "a.rs\n"),
        tool_row(6, "weird id/1", "myhost"),
        tool_row(7, "ghost", "answers nothing"),
        tool_row(8, long, "/work"),
        assistant_with(9, "Done.", vec![]),
        row(10, Role::User, "thanks"),
        row(11, Role::User, "and one more thing"),
    ];
    let out = build_entries(&ctx(), None, Some("My title"), None, &rows);
    let entries = parse(&out.lines);

    assert_eq!(entries[0]["type"], "custom-title");
    assert_eq!(entries[0]["customTitle"], "My title");
    let msgs = chain(&entries);
    let shape: Vec<&str> = msgs.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(shape, ["user", "assistant", "user", "assistant", "user"]);
    for pair in msgs.windows(2) {
        assert_eq!(
            pair[1]["parentUuid"], pair[0]["uuid"],
            "entries chain one after another"
        );
    }
    assert_eq!(msgs[0]["parentUuid"], Value::Null);
    assert_eq!(msgs[0]["message"]["content"], "build it");
    for e in &msgs {
        assert_eq!(e["entrypoint"], "cli");
        assert_eq!(e["version"], "9.9.9");
        assert_eq!(e["gitBranch"], "main");
        assert_eq!(e["cwd"], CWD);
        assert_eq!(e["sessionId"], "sess");
    }

    let blocks = msgs[1]["message"]["content"].as_array().unwrap();
    assert_eq!(blocks[0]["text"], "Running two things.");
    let uses: Vec<&Value> = blocks.iter().filter(|b| b["type"] == "tool_use").collect();
    assert_eq!(uses.len(), 4, "parallel calls share one assistant entry");
    assert_eq!(uses[0]["name"], "Bash");
    assert_eq!(uses[0]["input"], json!({"command": "ls", "timeout": 4000}));
    assert_eq!(uses[1]["name"], "Read");
    assert_eq!(uses[1]["input"], json!({"file_path": "/etc/hostname"}));
    assert_eq!(uses[2]["name"], "mcp__forge__spawn_agents");
    assert_eq!(
        uses[3]["id"], long,
        "ids Claude Code would accept as they are are kept"
    );
    assert_eq!(msgs[1]["message"]["stop_reason"], "tool_use");

    let id_ok = |id: &str| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    let results = msgs[2]["message"]["content"].as_array().unwrap();
    assert_eq!(
        results.len(),
        4,
        "one result per call, in call order, in ONE entry"
    );
    for (u, r) in uses.iter().zip(results) {
        assert!(id_ok(u["id"].as_str().unwrap()));
        assert_eq!(r["type"], "tool_result");
        assert_eq!(
            r["tool_use_id"], u["id"],
            "the result carries the same sanitized id"
        );
    }
    assert_eq!(results[0]["content"], "a.rs\n");
    assert_eq!(
        results[2]["content"], "[no result recorded]",
        "an orphan call gets a placeholder"
    );
    assert!(
        !out.lines.concat().contains("answers nothing"),
        "a result with no call is dropped"
    );
    assert!(!out.lines.concat().contains("display copy"));
    assert!(!out.lines.concat().contains("[time] now"));
    assert!(!out.lines.concat().contains("keep going"));

    assert_eq!(msgs[3]["message"]["content"][0]["text"], "Done.");
    assert_eq!(
        msgs[4]["message"]["content"], "thanks\n\nand one more thing",
        "consecutive user rows become one entry"
    );
    let last = entries.last().unwrap();
    assert_eq!(last["type"], "last-prompt");
    assert_eq!(last["leafUuid"], msgs[4]["uuid"]);
}

#[test]
fn tool_ids_are_sanitized_deterministically_and_unique_per_turn() {
    assert_eq!(cc_tool_id("call_0", 4), cc_tool_id("call_0", 4));
    assert_ne!(
        cc_tool_id("call_0", 4),
        cc_tool_id("call_0", 9),
        "the same id reused in another turn differs"
    );
    assert_eq!(
        cc_tool_id("toolu_01ABCDEFGHIJKLMNOP", 4),
        "toolu_01ABCDEFGHIJKLMNOP"
    );
    for id in ["", "a b", "weird id/1", "é", "x"] {
        let out = cc_tool_id(id, 3);
        assert!(
            !out.is_empty()
                && out
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "{out}"
        );
    }
}

#[test]
fn a_compaction_summary_becomes_a_boundary_and_summary_entry() {
    let rows = vec![row(5, Role::User, "next"), assistant_with(6, "ok", vec![])];
    let out = build_entries(
        &ctx(),
        Some("leafleaf"),
        None,
        Some("We built the thing."),
        &rows,
    );
    let entries = parse(&out.lines);
    let boundary = &entries[0];
    assert_eq!(boundary["type"], "system");
    assert_eq!(boundary["subtype"], "compact_boundary");
    assert_eq!(boundary["parentUuid"], Value::Null);
    assert_eq!(boundary["logicalParentUuid"], "leafleaf");
    let summary = &entries[1];
    assert_eq!(summary["isCompactSummary"], true);
    assert_eq!(summary["isVisibleInTranscriptOnly"], true);
    assert_eq!(summary["parentUuid"], boundary["uuid"]);
    assert!(summary["message"]["content"]
        .as_str()
        .unwrap()
        .starts_with("This session is being continued"));
    assert!(summary["message"]["content"]
        .as_str()
        .unwrap()
        .ends_with("We built the thing."));
    assert_eq!(entries[2]["parentUuid"], summary["uuid"]);
    assert_eq!(entries[2]["message"]["content"], "next");
}

fn forge_session(store: &Store) -> String {
    let id = store.create_session(CWD, "Default").unwrap();
    store
        .set_session_pinned_model(&id, Some("claude-cli::claude-haiku-5-5"))
        .unwrap();
    id
}

fn add(store: &Store, id: &str, role: Role, content: &str) {
    let seq = store.next_message_seq(id).unwrap();
    let model = (role == Role::Assistant).then_some("claude-cli::claude-haiku-5-5");
    store
        .add_message_full(id, seq, role, content, model, &[], None)
        .unwrap();
}

fn texts(store: &Store, id: &str) -> Vec<(Role, String)> {
    store
        .load_all_messages(id)
        .unwrap()
        .into_iter()
        .filter(|m| m.role != Role::System && m.visibility.is_llm())
        .map(|m| (m.role, m.content))
        .collect()
}

fn lines_of(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn cc_texts(path: &Path) -> Vec<(String, String)> {
    lines_of(path)
        .into_iter()
        .filter(|e| {
            matches!(e["type"].as_str(), Some("user" | "assistant"))
                && e["isCompactSummary"].is_null()
        })
        .map(|e| {
            let c = &e["message"]["content"];
            let text = c
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| c[0]["text"].as_str().unwrap_or_default().to_string());
            (e["type"].as_str().unwrap().to_string(), text)
        })
        .collect()
}

fn leaf(path: &Path) -> String {
    lines_of(path)
        .iter()
        .rev()
        .find_map(|e| e["uuid"].as_str().map(str::to_string))
        .unwrap()
}

/// Lines a Claude Code session would add for one typed prompt and its answer, with an
/// attachment entry in between, the way real transcripts chain.
fn cc_turn(path: &Path, prompt: &str, answer: &str) {
    let parent = leaf(path);
    let (u, at, a) = (
        forge_types::new_id(),
        forge_types::new_id(),
        forge_types::new_id(),
    );
    let base = |kind: &str, uuid: &str, parent: &str| {
        json!({"type": kind, "uuid": uuid, "parentUuid": parent, "isSidechain": false, "entrypoint": "cli",
               "cwd": CWD, "timestamp": "2026-10-12T10:00:00.000Z", "userType": "external"})
    };
    let mut user = base("user", &u, &parent);
    user["message"] = json!({"role": "user", "content": prompt});
    let mut attach = base("attachment", &at, &u);
    attach["attachment"] = json!({"type": "date", "date": "2026-10-12"});
    let mut asst = base("assistant", &a, &at);
    asst["message"] = json!({"id": format!("msg_{a}"), "role": "assistant", "model": "claude-haiku-5-5",
        "content": [{"type": "text", "text": answer}]});
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for v in [
        user,
        attach,
        asst,
        json!({"type": "last-prompt", "lastPrompt": prompt, "leafUuid": a}),
        json!({"type": "cost-state", "totalCostUSD": "0.01"}),
    ] {
        writeln!(f, "{v}").unwrap();
    }
}

struct Rig {
    store: Store,
    projects: tempfile::TempDir,
    forge: String,
}

impl Rig {
    fn new() -> Self {
        let store = Store::open_in_memory().unwrap();
        let forge = forge_session(&store);
        add(&store, &forge, Role::User, "q1");
        add(&store, &forge, Role::Assistant, "a1");
        Rig {
            store,
            projects: tempfile::tempdir().unwrap(),
            forge,
        }
    }

    fn export(&self) -> sync::ExportReport {
        export_to_claude_in(&self.store, &self.forge, self.projects.path(), "9.9.9").unwrap()
    }

    fn cc_path(&self) -> PathBuf {
        PathBuf::from(
            self.store
                .cc_link_for_forge(&self.forge)
                .unwrap()
                .unwrap()
                .cc_path,
        )
    }

    fn mirror(&self) -> sync::MirrorReport {
        mirror_from_claude(&self.store, &self.cc_path(), "Default").unwrap()
    }
}

#[test]
fn the_first_export_creates_a_session_file_and_a_link() {
    let rig = Rig::new();
    let report = rig.export();
    let path = rig.cc_path();
    let expected_dir = rig.projects.path().join("-work-proj");
    assert_eq!(
        path,
        expected_dir.join(format!("{}.jsonl", report.cc_session_id))
    );
    assert!(
        cc_fs::is_interactive(&path),
        "what Forge writes is an interactive session"
    );
    assert_eq!(
        cc_texts(&path),
        [
            ("user".into(), "q1".into()),
            ("assistant".into(), "a1".into())
        ]
    );
    let link = rig.store.cc_link_for_forge(&rig.forge).unwrap().unwrap();
    assert_eq!(
        link.cc_synced_bytes as u64,
        std::fs::metadata(&path).unwrap().len()
    );
    assert_eq!(link.forge_synced_seq, 1);
    assert_eq!(link.cc_last_uuid.unwrap(), leaf(&path));
    assert!(std::fs::read_dir(&expected_dir).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".tmp")));
}

#[test]
fn exporting_twice_with_nothing_new_changes_nothing() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    let before = std::fs::read(&path).unwrap();
    let again = rig.export();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(again.warning.is_none());
    let mirrored = rig.mirror();
    assert_eq!(
        mirrored.kind,
        Mirrored::Unchanged,
        "what Forge just wrote is not new to Forge"
    );
    assert_eq!(texts(&rig.store, &rig.forge).len(), 2);
}

#[test]
fn a_forge_turn_is_appended_after_the_current_leaf_and_only_once() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    let leaf_before = leaf(&path);
    let count = |p: &Path| std::fs::read_to_string(p).unwrap().lines().count();
    let lines_before = count(&path);
    add(&rig.store, &rig.forge, Role::User, "q2");
    add(&rig.store, &rig.forge, Role::Assistant, "a2");
    rig.export();
    assert_eq!(
        count(&path),
        lines_before + 3,
        "user, assistant and the last-prompt marker"
    );
    let all = lines_of(&path);
    let q2 = all
        .iter()
        .find(|e| e["message"]["content"] == "q2")
        .unwrap();
    assert_eq!(q2["parentUuid"], leaf_before);
    rig.export();
    assert_eq!(count(&path), lines_before + 3);
    assert_eq!(
        cc_texts(&path)
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>(),
        ["q1", "a1", "q2", "a2"]
    );
}

#[test]
fn a_shrunk_claude_code_transcript_gets_forge_turns_under_its_real_last_entry() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    let text = std::fs::read_to_string(&path).unwrap();
    let keep: Vec<&str> = text
        .lines()
        .scan(false, |done, line| {
            if *done {
                return None;
            }
            *done = line.contains("\"uuid\"");
            Some(line)
        })
        .collect();
    std::fs::write(&path, format!("{}\n", keep.join("\n"))).unwrap();
    let anchor = leaf(&path);
    add(&rig.store, &rig.forge, Role::User, "q2");
    add(&rig.store, &rig.forge, Role::Assistant, "a2");
    rig.export();
    let all = lines_of(&path);
    let q2 = all
        .iter()
        .find(|e| e["message"]["content"] == "q2")
        .unwrap();
    assert_eq!(
        q2["parentUuid"], anchor,
        "chained to an entry the file still holds"
    );
}

#[test]
fn switching_back_and_forth_with_turns_on_each_side_never_duplicates() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    cc_turn(&path, "q2", "a2");
    assert_eq!(rig.mirror().kind, Mirrored::Appended(2));
    add(&rig.store, &rig.forge, Role::User, "q3");
    add(&rig.store, &rig.forge, Role::Assistant, "a3");
    rig.export();
    cc_turn(&path, "q4", "a4");
    let report = rig.mirror();
    assert_eq!(report.kind, Mirrored::Appended(2));
    assert!(report.warning.is_none());
    // Settle: nothing more moves either way.
    let bytes = std::fs::read(&path).unwrap();
    rig.export();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(rig.mirror().kind, Mirrored::Unchanged);

    let want: Vec<&str> = vec!["q1", "a1", "q2", "a2", "q3", "a3", "q4", "a4"];
    let forge: Vec<String> = texts(&rig.store, &rig.forge)
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    assert_eq!(forge, want, "Forge holds every message once, in order");
    let cc: Vec<String> = cc_texts(&path).into_iter().map(|(_, t)| t).collect();
    assert_eq!(cc, want, "Claude Code holds every message once, in order");
}

#[test]
fn a_session_imported_from_claude_code_switches_back_incrementally() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{}.jsonl", forge_types::new_id()));
    let first = json!({"type": "user", "uuid": "u1", "parentUuid": null, "isSidechain": false,
        "entrypoint": "cli", "cwd": CWD, "timestamp": "2026-10-12T09:00:00.000Z",
        "message": {"role": "user", "content": "hello from claude"}});
    let second = json!({"type": "assistant", "uuid": "a1", "parentUuid": "u1", "isSidechain": false,
        "entrypoint": "cli", "cwd": CWD, "timestamp": "2026-10-12T09:00:01.000Z",
        "message": {"id": "m1", "role": "assistant", "model": "claude-haiku-5-5",
                    "content": [{"type": "text", "text": "hi"}]}});
    std::fs::write(&path, format!("{first}\n{second}\n")).unwrap();
    let store = Store::open_in_memory().unwrap();
    let imported = mirror_from_claude(&store, &path, "Default").unwrap();
    assert_eq!(imported.kind, Mirrored::Imported);
    let link = store
        .cc_link_for_forge(&imported.forge_id)
        .unwrap()
        .unwrap();
    assert_eq!(link.cc_last_uuid.as_deref(), Some("a1"));
    assert_eq!(link.forge_synced_seq, 1);
    cc_turn(&path, "more", "sure");
    let next = mirror_from_claude(&store, &path, "Default").unwrap();
    assert_eq!(
        (next.kind, next.forge_id.as_str()),
        (Mirrored::Appended(2), imported.forge_id.as_str())
    );
    assert_eq!(texts(&store, &imported.forge_id).len(), 4);
    // And the way back appends only what Forge gained, after Claude Code's own leaf.
    add(&store, &imported.forge_id, Role::User, "from forge");
    let projects = tempfile::tempdir().unwrap();
    export_to_claude_in(&store, &imported.forge_id, projects.path(), "9.9.9").unwrap();
    assert_eq!(cc_texts(&path).last().unwrap().1, "from forge");
    assert_eq!(cc_texts(&path).len(), 5);
}

#[test]
fn when_both_sides_changed_forge_turns_go_to_a_new_claude_code_session() {
    let rig = Rig::new();
    let first = rig.export();
    let path = rig.cc_path();
    cc_turn(&path, "cc-q", "cc-a");
    let claude_before = std::fs::read(&path).unwrap();
    add(&rig.store, &rig.forge, Role::User, "forge-q");
    let report = rig.export();
    assert!(report.diverged);
    assert_ne!(report.cc_session_id, first.cc_session_id);
    let warning = report.warning.as_deref().unwrap();
    assert!(warning.contains("both sides had new turns"), "{warning}");
    assert!(warning.contains(&first.cc_session_id), "{warning}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        claude_before,
        "the Claude Code session is left exactly as it was"
    );
    let fresh = rig.cc_path();
    assert_ne!(fresh, path);
    let texts_of = |p: &Path| -> Vec<String> { cc_texts(p).into_iter().map(|(_, t)| t).collect() };
    assert_eq!(texts_of(&fresh), ["q1", "a1", "forge-q"]);
    assert_eq!(texts_of(&path), ["q1", "a1", "cc-q", "cc-a"]);
    assert_resumable(&fresh);
    let link = rig.store.cc_link_for_forge(&rig.forge).unwrap().unwrap();
    assert_eq!(link.cc_session_id, report.cc_session_id);
    assert!(rig.export().warning.is_none(), "the new pair is in sync");
}

#[test]
fn when_both_sides_changed_claude_code_turns_open_a_new_forge_session() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    cc_turn(&path, "cc-q", "cc-a");
    add(&rig.store, &rig.forge, Role::User, "forge-q");
    let mirrored = rig.mirror();
    assert_eq!(mirrored.kind, Mirrored::Diverged);
    assert_ne!(mirrored.forge_id, rig.forge);
    let warning = mirrored.warning.as_deref().unwrap();
    assert!(warning.contains("both sides had new turns"), "{warning}");
    assert!(warning.contains(&rig.forge), "{warning}");
    let said =
        |id: &str| -> Vec<String> { texts(&rig.store, id).into_iter().map(|(_, t)| t).collect() };
    assert_eq!(
        said(&rig.forge),
        ["q1", "a1", "forge-q"],
        "Forge's version is untouched"
    );
    assert_eq!(said(&mirrored.forge_id), ["q1", "a1", "cc-q", "cc-a"]);
    assert!(rig
        .store
        .cc_link_for_forge(&mirrored.forge_id)
        .unwrap()
        .is_some());
    assert!(rig.store.cc_link_for_forge(&rig.forge).unwrap().is_none());
    assert_eq!(
        mirror_from_claude(&rig.store, &path, "Default")
            .unwrap()
            .kind,
        Mirrored::Unchanged,
        "the new pair is in sync"
    );
}

#[test]
fn exported_turns_never_carry_a_timestamp_older_than_what_the_file_already_holds() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"timestamp\":\"20", "\"timestamp\":\"29");
    std::fs::write(&path, &text).unwrap();
    assert!(text.contains("\"timestamp\":\"29"));
    add(&rig.store, &rig.forge, Role::User, "q2");
    let report = rig.export();
    assert!(!report.diverged);
    assert_resumable(&path);
}

#[test]
fn an_unlinked_transcript_is_open_when_a_claude_runs_in_the_directory_it_records() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().display().to_string();
    let projects = tempfile::tempdir().unwrap();
    let dir = projects.path().join(cc_fs::slug(&cwd));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("abc.jsonl");
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type": "user", "uuid": "u", "entrypoint": "cli", "cwd": cwd,
                   "message": {"role": "user", "content": "hi"}})
        ),
    )
    .unwrap();
    assert_eq!(cc_fs::recorded_cwd(&path).as_deref(), Some(cwd.as_str()));
    let store = Store::open_in_memory().unwrap();
    let mut claude = std::process::Command::new("bash")
        .args(["-c", "exec -a claude sleep 30"])
        .current_dir(work.path())
        .spawn()
        .unwrap();
    let why = claude_open_reason(&store, &path, "abc");
    let _ = claude.kill();
    let _ = claude.wait();
    assert!(why.is_some(), "written just now, claude running in {cwd}");
}

#[test]
fn a_compaction_on_the_claude_code_side_compacts_forge_the_same_way() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    let logical = leaf(&path);
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let lines = [
        json!({"type": "system", "subtype": "compact_boundary", "uuid": "b1", "parentUuid": null,
               "logicalParentUuid": logical, "isSidechain": false, "compactMetadata": {"trigger": "manual"}}),
        json!({"type": "user", "uuid": "s1", "parentUuid": "b1", "isCompactSummary": true, "isSidechain": false,
               "timestamp": "2026-10-12T11:00:00.000Z",
               "message": {"role": "user", "content": "This session is being continued.\n\nSummary:\nwe did q1"}}),
        json!({"type": "user", "uuid": "u9", "parentUuid": "s1", "isSidechain": false,
               "timestamp": "2026-10-12T11:00:01.000Z", "message": {"role": "user", "content": "after"}}),
    ];
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
    drop(f);
    assert_eq!(
        rig.mirror().kind,
        Mirrored::Appended(2),
        "the summary row and what followed"
    );
    let live = rig.store.load_messages(&rig.forge).unwrap();
    assert_eq!(live.len(), 2, "summary + what followed");
    assert!(live[0].content.ends_with("we did q1"));
    assert_eq!(live[1].content, "after");
    assert_eq!(
        rig.store.load_all_messages(&rig.forge).unwrap().len(),
        4,
        "older turns stay in history"
    );
    let bytes = std::fs::read(&path).unwrap();
    rig.export();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "the summary is not echoed back"
    );
}

#[test]
fn a_forge_compaction_since_the_last_sync_appends_a_boundary_and_the_live_rows() {
    let rig = Rig::new();
    rig.export();
    add(&rig.store, &rig.forge, Role::User, "q2");
    add(&rig.store, &rig.forge, Role::Assistant, "a2");
    rig.store
        .compact_session_store(&rig.forge, "Forge summary of q1.", 2)
        .unwrap();
    add(&rig.store, &rig.forge, Role::User, "q3");
    let path = rig.cc_path();
    let leaf_before = leaf(&path);
    rig.export();
    let all = lines_of(&path);
    let boundary = all
        .iter()
        .find(|e| e["subtype"] == "compact_boundary")
        .unwrap();
    assert_eq!(boundary["logicalParentUuid"], leaf_before);
    let summary = all.iter().find(|e| e["isCompactSummary"] == true).unwrap();
    assert!(summary["message"]["content"]
        .as_str()
        .unwrap()
        .contains("Forge summary of q1."));
    let after: Vec<String> = all
        .iter()
        .skip_while(|e| e["isCompactSummary"] != true)
        .skip(1)
        .filter(|e| e["uuid"].is_string())
        .map(|e| {
            let c = &e["message"]["content"];
            c.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| c[0]["text"].as_str().unwrap().to_string())
        })
        .collect();
    assert_eq!(
        after,
        ["q2", "a2", "q3"],
        "the live rows follow the summary"
    );
    let bytes = std::fs::read(&path).unwrap();
    rig.export();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "and the summary is only emitted once"
    );
}

#[test]
fn a_rewound_claude_code_session_is_reimported_as_a_new_forge_session() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    let first_user = lines_of(&path)
        .iter()
        .find(|e| e["type"] == "user")
        .unwrap()["uuid"]
        .as_str()
        .unwrap()
        .to_string();
    let branch = json!({"type": "user", "uuid": "rewound", "parentUuid": first_user, "isSidechain": false,
        "timestamp": "2026-10-12T12:00:00.000Z", "message": {"role": "user", "content": "a different path"}});
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(f, "{branch}").unwrap();
    drop(f);
    let report = rig.mirror();
    assert_eq!(report.kind, Mirrored::Reimported);
    assert_ne!(report.forge_id, rig.forge);
    assert!(report.warning.unwrap().contains("rewound"));
    let link = rig
        .store
        .cc_link_for_cc(
            &rig.store
                .cc_link_for_forge(&report.forge_id)
                .unwrap()
                .unwrap()
                .cc_session_id,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        link.forge_session_id, report.forge_id,
        "the link follows the new session"
    );
    assert!(rig.store.cc_link_for_forge(&rig.forge).unwrap().is_none());
    assert_eq!(
        texts(&rig.store, &report.forge_id).last().unwrap().1,
        "a different path"
    );
}

#[test]
fn a_half_written_last_line_is_left_for_the_next_sync() {
    let rig = Rig::new();
    rig.export();
    let path = rig.cc_path();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    write!(f, "{{\"type\":\"user\",\"uuid\":\"half\",\"parentU").unwrap();
    drop(f);
    assert_eq!(rig.mirror().kind, Mirrored::Unchanged);
    let link = rig.store.cc_link_for_forge(&rig.forge).unwrap().unwrap();
    assert!(
        (link.cc_synced_bytes as u64) < std::fs::metadata(&path).unwrap().len(),
        "the partial line is not consumed"
    );
}

#[test]
fn one_session_links_to_at_most_one_other() {
    let rig = Rig::new();
    rig.export();
    let first = rig.store.cc_link_for_forge(&rig.forge).unwrap().unwrap();
    let other = forge_session(&rig.store);
    add(&rig.store, &other, Role::User, "x");
    let mut stolen = first.clone();
    stolen.forge_session_id = other.clone();
    rig.store.write_cc_link(&stolen).unwrap();
    assert!(rig.store.cc_link_for_forge(&rig.forge).unwrap().is_none());
    assert_eq!(
        rig.store
            .cc_link_for_cc(&first.cc_session_id)
            .unwrap()
            .unwrap()
            .forge_session_id,
        other
    );
}

fn args(session: Option<&str>, to: Option<SwitchTarget>) -> SwitchArgs {
    SwitchArgs {
        session: session.map(String::from),
        to,
        dry_run: false,
        no_launch: false,
        force: false,
    }
}

#[test]
fn naming_a_session_picks_its_tool_and_the_opposite_destination() {
    let rig = Rig::new();
    let projects = rig.projects.path();
    let prefix = &rig.forge[..8];
    let (src, to) = resolve(&rig.store, &args(Some(prefix), None), CWD, projects).unwrap();
    assert_eq!(
        (src, to),
        (
            Source::Forge {
                id: rig.forge.clone()
            },
            SwitchTarget::Claude
        )
    );
    assert!(
        resolve(
            &rig.store,
            &args(Some(prefix), Some(SwitchTarget::Forge)),
            CWD,
            projects
        )
        .is_err(),
        "unlinked: nothing to switch"
    );
    assert!(resolve(&rig.store, &args(Some("nope-nothing"), None), CWD, projects).is_err());

    rig.export();
    let path = rig.cc_path();
    let (src, to) = resolve(&rig.store, &args(path.to_str(), None), CWD, projects).unwrap();
    assert!(matches!(src, Source::Claude { .. }));
    assert_eq!(to, SwitchTarget::Forge);
    // `--to claude` with the Claude Code id of a linked pair means: bring the Forge side across.
    let (src, to) = resolve(
        &rig.store,
        &args(path.to_str(), Some(SwitchTarget::Claude)),
        CWD,
        projects,
    )
    .unwrap();
    assert_eq!(
        (src, to),
        (
            Source::Forge {
                id: rig.forge.clone()
            },
            SwitchTarget::Claude
        )
    );
}

#[test]
fn with_no_argument_the_newer_side_of_this_directory_is_carried_over() {
    let store = Store::open_in_memory().unwrap();
    let projects = tempfile::tempdir().unwrap();
    assert!(resolve(&store, &args(None, None), CWD, projects.path()).is_err());

    let forge = forge_session(&store);
    add(&store, &forge, Role::User, "only forge");
    let (src, _) = resolve(&store, &args(None, None), CWD, projects.path()).unwrap();
    assert_eq!(src, Source::Forge { id: forge.clone() });

    let dir = projects.path().join(cc_fs::slug(CWD));
    std::fs::create_dir_all(&dir).unwrap();
    let cc = dir.join("11111111-2222-4333-8444-555555555555.jsonl");
    std::fs::write(
        &cc,
        r#"{"type":"user","uuid":"u","entrypoint":"cli","message":{"role":"user","content":"hi"}}"#
            .to_string()
            + "\n",
    )
    .unwrap();
    let set_mtime = |secs: i64| {
        let t = if secs >= 0 {
            std::time::SystemTime::now() + std::time::Duration::from_secs(secs as u64)
        } else {
            std::time::SystemTime::now() - std::time::Duration::from_secs((-secs) as u64)
        };
        std::fs::File::options()
            .write(true)
            .open(&cc)
            .unwrap()
            .set_modified(t)
            .unwrap();
    };
    set_mtime(600);
    let (src, to) = resolve(&store, &args(None, None), CWD, projects.path()).unwrap();
    assert!(
        matches!(src, Source::Claude { .. }),
        "Claude Code was used last"
    );
    assert_eq!(to, SwitchTarget::Forge);
    set_mtime(-3600);
    let (src, to) = resolve(&store, &args(None, None), CWD, projects.path()).unwrap();
    assert_eq!(
        (src, to),
        (Source::Forge { id: forge.clone() }, SwitchTarget::Claude),
        "Forge was used last"
    );
    let (src, _) = resolve(
        &store,
        &args(None, Some(SwitchTarget::Forge)),
        CWD,
        projects.path(),
    )
    .unwrap();
    assert!(
        matches!(src, Source::Claude { .. }),
        "--to forge always takes the Claude Code side"
    );
}

#[test]
fn a_linked_pair_goes_the_way_the_new_turns_are() {
    let rig = Rig::new();
    let projects = rig.projects.path();
    rig.export();
    let path = rig.cc_path();
    let pick = || {
        resolve(&rig.store, &args(None, None), CWD, projects)
            .unwrap()
            .0
    };
    // Nothing new on either side: you are where the last switch put you, so move on from there.
    assert!(matches!(pick(), Source::Claude { .. }));
    add(&rig.store, &rig.forge, Role::User, "forge turn");
    assert_eq!(
        pick(),
        Source::Forge {
            id: rig.forge.clone()
        }
    );
    rig.export();
    cc_turn(&path, "claude turn", "answer");
    assert!(matches!(pick(), Source::Claude { .. }));
    // Forge's own system notes are not turns.
    rig.mirror();
    rig.store
        .add_ui_note(
            &rig.forge,
            rig.store.next_message_seq(&rig.forge).unwrap(),
            Role::System,
            "note",
        )
        .unwrap();
    assert!(
        matches!(pick(), Source::Forge { .. }),
        "after mirroring into Forge the last target was Forge"
    );
}

#[test]
fn launch_arguments_carry_mode_and_model_across() {
    let l = Launch::claude(
        "cc-id",
        Some("claude-haiku-5-5"),
        "AcceptEdits",
        "/work/proj",
    );
    assert_eq!(l.program, PathBuf::from("claude"));
    assert_eq!(
        l.args,
        [
            "--resume",
            "cc-id",
            "--model",
            "claude-haiku-5-5",
            "--permission-mode",
            "acceptEdits"
        ]
    );
    assert_eq!(l.dir, Some(PathBuf::from("/work/proj")));
    let l = Launch::claude("cc-id", None, "Bypass", "/w");
    assert_eq!(
        l.args,
        ["--resume", "cc-id", "--dangerously-skip-permissions"]
    );
    assert_eq!(
        Launch::claude("c", None, "Default", "/w").args,
        ["--resume", "c"]
    );
    let f = Launch::forge("fid", Some("bypassPermissions"), "/w").unwrap();
    assert_eq!(f.args, ["chat", "--resume", "fid", "--mode", "bypass"]);
    assert_eq!(
        Launch::forge("fid", Some("default"), "/w").unwrap().args,
        ["chat", "--resume", "fid"]
    );
    assert_eq!(
        Launch::forge("fid", Some("plan"), "/w")
            .unwrap()
            .args
            .last()
            .unwrap(),
        "plan"
    );
}

#[test]
fn a_non_claude_pin_is_noted_and_a_claude_pin_becomes_the_model_flag() {
    let rig = Rig::new();
    let (launch, note) = claude_launch(&rig.store, &rig.forge, "cc").unwrap();
    assert!(launch
        .args
        .windows(2)
        .any(|w| w == ["--model", "claude-haiku-5-5"]));
    assert!(note.is_none());
    rig.store
        .set_session_pinned_model(&rig.forge, Some("opencode::muse"))
        .unwrap();
    let (launch, note) = claude_launch(&rig.store, &rig.forge, "cc").unwrap();
    assert!(!launch.args.contains(&"--model".to_string()));
    assert!(note.unwrap().contains("opencode::muse"));
}

/// A transcript as Claude Code writes it for a busy session: parallel calls, a call that never got
/// a result, thinking, an image, a sidechain, a rewound branch and slash-command plumbing.
fn kitchen_sink(path: &Path) {
    let big = "ünï😀 ".repeat(60_000);
    let base = |kind: &str, uuid: &str, parent: Option<&str>, ts: &str| {
        json!({"type": kind, "uuid": uuid, "parentUuid": parent, "isSidechain": false,
               "entrypoint": "cli", "cwd": CWD, "sessionId": "ignored", "timestamp": ts,
               "userType": "external", "version": "2.1.0"})
    };
    let with = |mut v: Value, k: &str, m: Value| {
        v[k] = m;
        v
    };
    let lines = vec![
        json!({"type": "file-history-snapshot", "messageId": "m0", "snapshot": {}}),
        with(
            base("user", "k1", None, "2026-10-12T09:00:00.000Z"),
            "message",
            json!({"role": "user", "content": "<command-name>/model</command-name>"}),
        ),
        with(
            base("user", "k2", Some("k1"), "2026-10-12T09:00:01.000Z"),
            "message",
            json!({"role": "user", "content": [
                {"type": "text", "text": "what is in this picture?"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}]}),
        ),
        with(
            base("assistant", "k3", Some("k2"), "2026-10-12T09:00:02.000Z"),
            "message",
            json!({"id": "msg_1", "role": "assistant", "model": "claude-opus-5-5", "content": [
                {"type": "thinking", "thinking": "hmm", "signature": "sig"}]}),
        ),
        with(
            base("assistant", "k4", Some("k3"), "2026-10-12T09:00:03.000Z"),
            "message",
            json!({"id": "msg_1", "role": "assistant", "model": "claude-opus-5-5", "content": [
                {"type": "tool_use", "id": "toolu_01AAAAAAAAAAAAAAAA", "name": "Bash", "input": {"command": "ls"}}]}),
        ),
        with(
            base("assistant", "k5", Some("k4"), "2026-10-12T09:00:03.500Z"),
            "message",
            json!({"id": "msg_1", "role": "assistant", "model": "claude-opus-5-5", "content": [
                {"type": "tool_use", "id": "toolu_01BBBBBBBBBBBBBBBB", "name": "Read", "input": {"file_path": "/etc/hostname"}},
                {"type": "tool_use", "id": "toolu_01CCCCCCCCCCCCCCCC", "name": "Bash", "input": {"command": "never answered"}}]}),
        ),
        with(
            base("user", "k6", Some("k5"), "2026-10-12T09:00:04.000Z"),
            "message",
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_01AAAAAAAAAAAAAAAA", "content": big}]}),
        ),
        with(
            base("user", "k7", Some("k6"), "2026-10-12T09:00:05.000Z"),
            "message",
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_01BBBBBBBBBBBBBBBB", "content": [{"type": "text", "text": "myhost"}]}]}),
        ),
        {
            let mut v = with(
                base("assistant", "side", Some("k7"), "2026-10-12T09:00:05.500Z"),
                "message",
                json!({"id": "msg_s", "role": "assistant", "model": "claude-haiku-5-5",
                       "content": [{"type": "text", "text": "subagent chatter"}]}),
            );
            v["isSidechain"] = json!(true);
            v
        },
        with(
            base("assistant", "k8", Some("k7"), "2026-10-12T09:00:06.000Z"),
            "message",
            json!({"id": "msg_2", "role": "assistant", "model": "claude-opus-5-5",
                   "content": [{"type": "text", "text": "It is a cat."}]}),
        ),
        with(
            base("user", "k9", Some("k8"), "2026-10-12T09:00:07.000Z"),
            "message",
            json!({"role": "user", "content": "thanks"}),
        ),
    ];
    let mut f = std::fs::File::create(path).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

/// What `claude --resume` needs of a transcript, checked structurally.
fn assert_resumable(path: &Path) {
    let all = lines_of(path);
    let sid = all[0]["sessionId"].clone();
    let mut seen: Vec<&str> = Vec::new();
    let mut last_ts = String::new();
    let mut last_role = "";
    let mut open_calls: Vec<String> = Vec::new();
    for e in &all {
        assert_eq!(e["sessionId"], sid, "one session id throughout: {e}");
        let Some(uuid) = e["uuid"].as_str() else {
            continue;
        };
        match e["parentUuid"].as_str() {
            Some(p) => assert!(seen.contains(&p), "parent {p} precedes {uuid}"),
            None => assert!(
                seen.is_empty() || e["subtype"] == "compact_boundary",
                "only the first entry has no parent"
            ),
        }
        assert!(!seen.contains(&uuid), "uuid {uuid} is unique");
        seen.push(uuid);
        let ts = e["timestamp"].as_str().unwrap().to_string();
        assert!(
            ts > last_ts,
            "timestamps strictly increase: {last_ts} < {ts}"
        );
        last_ts = ts;
        if e["subtype"] == "compact_boundary" {
            continue;
        }
        let role = e["message"]["role"].as_str().unwrap();
        let content = &e["message"]["content"];
        let blocks: Vec<Value> = match content {
            Value::String(s) => {
                assert!(!s.trim().is_empty(), "no empty content: {e}");
                vec![json!({"type": "text", "text": s})]
            }
            Value::Array(b) => b.clone(),
            other => panic!("content is {other}"),
        };
        assert!(!blocks.is_empty());
        for b in &blocks {
            if b["type"] == "text" {
                assert!(!b["text"].as_str().unwrap().trim().is_empty(), "{e}");
            }
        }
        if role == "assistant" {
            assert_ne!(last_role, "assistant", "assistant entries do not repeat");
            assert!(open_calls.is_empty());
            open_calls = blocks
                .iter()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| b["id"].as_str().unwrap().to_string())
                .collect();
        } else {
            let results: Vec<String> = blocks
                .iter()
                .filter(|b| b["type"] == "tool_result")
                .map(|b| b["tool_use_id"].as_str().unwrap().to_string())
                .collect();
            let mut want = std::mem::take(&mut open_calls);
            let mut got = results.clone();
            want.sort();
            got.sort();
            assert_eq!(got, want, "every call is answered by the next user entry");
        }
        last_role = if role == "assistant" {
            "assistant"
        } else {
            "user"
        };
    }
    assert!(open_calls.is_empty(), "no call is left hanging at the end");
}

#[test]
fn a_busy_claude_code_session_survives_import_and_a_fresh_export() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{}.jsonl", forge_types::new_id()));
    kitchen_sink(&path);
    let store = Store::open_in_memory().unwrap();
    let imported = mirror_from_claude(&store, &path, "Default").unwrap();
    assert_eq!(imported.kind, Mirrored::Imported);
    let forge = imported.forge_id;
    let kinds: Vec<Role> = store
        .load_all_messages(&forge)
        .unwrap()
        .iter()
        .map(|m| m.role)
        .collect();
    assert_eq!(
        kinds,
        [
            Role::User,
            Role::User,
            Role::Assistant,
            Role::Tool,
            Role::Tool,
            Role::Tool,
            Role::Assistant,
            Role::User
        ],
        "sidechain and thinking-only lines are not messages; the unanswered call gets a result"
    );

    // Export it as a brand-new Claude Code session (as when the original file is gone).
    store.delete_cc_link(&forge).unwrap();
    let projects = tempfile::tempdir().unwrap();
    let report = export_to_claude_in(&store, &forge, projects.path(), "9.9.9").unwrap();
    let out = PathBuf::from(store.cc_link_for_forge(&forge).unwrap().unwrap().cc_path);
    assert_resumable(&out);
    let text = std::fs::read_to_string(&out).unwrap();
    assert_eq!(
        text.matches("it is a cat").count() + text.matches("It is a cat.").count(),
        1
    );
    assert!(!text.contains("subagent chatter"));
    assert!(
        text.contains(&"ünï😀 ".repeat(60_000)),
        "long output is carried whole"
    );
    assert_eq!(text.matches("never answered").count(), 1);
    assert!(text.contains(&report.cc_session_id));
}

#[test]
fn an_exported_session_that_used_forge_only_tools_is_still_found_as_the_users_session() {
    let rig = Rig::new();
    let seq = rig.store.next_message_seq(&rig.forge).unwrap();
    rig.store
        .add_message_full(
            &rig.forge,
            seq,
            Role::Assistant,
            "fanning out",
            Some("claude-cli::claude-haiku-5-5"),
            &[call("c1", "spawn_agents", json!({"tasks": []}))],
            None,
        )
        .unwrap();
    rig.store
        .add_message_full(&rig.forge, seq + 1, Role::Tool, "ok", None, &[], Some("c1"))
        .unwrap();
    rig.export();
    let path = rig.cc_path();
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("mcp__forge__spawn_agents"));
    let found = cc_fs::interactive_sessions(rig.projects.path(), CWD);
    assert_eq!(
        found.iter().map(|s| s.path.clone()).collect::<Vec<_>>(),
        [path],
        "the transcript Forge wrote is the one `forge switch` must find again"
    );
}
