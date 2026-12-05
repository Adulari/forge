use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::*;
use crate::app::App;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn row(agent: &str, id: &str, title: &str, cwd: Option<&str>) -> ImportRow {
    ImportRow {
        agent: agent.into(),
        id: id.into(),
        title: title.into(),
        cwd: cwd.map(str::to_string),
        cwd_exists: cwd.is_some(),
        modified: now() - 3 * 86_400,
        imported: false,
        linked: false,
        note: None,
        state: None,
    }
}

fn menu() -> ImportMenu {
    let mut m = ImportMenu::default();
    m.open("/home/me".into());
    m.apply_scan(Ok(vec![
        row("claude", "c1", "fix the flaky test", Some("/work/api")),
        row("codex", "x1", "list the files", Some("/work/cli")),
        ImportRow {
            imported: true,
            linked: true,
            ..row("claude", "c2", "already here", Some("/work/api"))
        },
        row("codex", "x2", "port the parser", None),
    ]));
    m
}

fn screen(app: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| render_import_menu(f, app, f.area())).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_search_and_agent_filters_narrow_the_list() {
    let mut m = menu();
    assert_eq!(m.visible().len(), 4);
    m.key(KeyKind::Tab);
    assert_eq!(m.agent, AgentFilter::Claude);
    assert_eq!(m.visible().len(), 2);
    m.key(KeyKind::Tab);
    assert_eq!(
        m.visible()
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["x1", "x2"]
    );
    m.key(KeyKind::Tab);
    assert_eq!(m.agent, AgentFilter::Settings);
    assert!(m.visible().is_empty());
    m.key(KeyKind::Tab);
    for c in "flaky".chars() {
        m.key(KeyKind::Char(c));
    }
    assert_eq!(m.visible().len(), 1);
    m.key(KeyKind::Esc);
    assert!(
        m.open && m.query.is_empty(),
        "the first Esc clears the search"
    );
    assert_eq!(m.key(KeyKind::Esc), ImportAction::Close);
}

#[test]
fn space_selects_and_imported_rows_cannot_be_selected() {
    let mut m = menu();
    m.key(KeyKind::Char(' '));
    assert_eq!(m.selected_count(), 1);
    m.cursor = 2;
    m.key(KeyKind::Char(' '));
    assert_eq!(m.selected_count(), 1, "an imported row stays out");
    m.key(KeyKind::Right);
    assert_eq!(m.selected_count(), 3, "select all skips what is imported");
    m.key(KeyKind::Left);
    assert_eq!(m.selected_count(), 0);
}

#[test]
fn enter_imports_the_selection_or_else_the_focused_row() {
    let mut m = menu();
    m.cursor = 1;
    assert_eq!(
        m.key(KeyKind::Enter),
        ImportAction::Import(vec![("codex".into(), "x1".into())])
    );
    assert!(m.importing);
    assert_eq!(m.key(KeyKind::Enter), ImportAction::None, "busy");
    m.finish_import(1, 0, 0);
    m.key(KeyKind::Right);
    let ImportAction::Import(picks) = m.key(KeyKind::Enter) else {
        panic!("import")
    };
    assert_eq!(picks.len(), 3);
}

#[test]
fn enter_on_a_claude_row_continues_it_and_a_linked_row_syncs_instead_of_refusing() {
    let mut m = menu();
    assert_eq!(m.key(KeyKind::Enter), ImportAction::Continue("c1".into()));
    assert!(m.importing);
    m.finish_continue();
    assert!(!m.open);

    let mut m = menu();
    m.cursor = 2;
    assert_eq!(m.visible()[2].id, "c2");
    assert!(m.visible()[2].linked);
    assert_eq!(m.key(KeyKind::Enter), ImportAction::Continue("c2".into()));

    let mut m = ImportMenu::default();
    m.open_claude("/home/me".into());
    assert_eq!(m.agent, AgentFilter::Claude);
}

#[test]
fn a_linked_row_is_marked_linked_on_screen() {
    let mut app = App::default();
    app.import_menu = menu();
    assert!(screen(&app, 100, 30).contains("linked"));
}

#[test]
fn the_summary_is_plural_aware() {
    assert_eq!(summary(1, 0, 0), "Imported 1 session");
    assert_eq!(summary(3, 1, 0), "Imported 3 sessions, 1 already in Forge");
    assert_eq!(
        summary(0, 2, 1),
        "Nothing new imported, 2 already in Forge, 1 failed"
    );
}

#[test]
fn it_renders_at_80x24_and_wide_with_the_fallback_hint() {
    let mut app = App::default();
    app.import_menu = menu();
    app.import_menu.key(KeyKind::Char(' '));
    for (w, h) in [(80, 24), (160, 40)] {
        let s = screen(&app, w, h);
        assert!(s.contains("Import conversations"), "{s}");
        assert!(s.contains("fix the flaky test"), "{s}");
        assert!(s.contains("linked"), "{s}");
        assert!(s.contains("1 selected"), "{s}");
        assert!(s.contains("3d ago"), "{s}");
        assert!(s.contains("Enter import"), "{s}");
    }
    app.import_menu.cursor = 3;
    assert!(screen(&app, 100, 30).contains("opens in /home/me"));
}

#[test]
fn an_empty_scan_and_a_failed_scan_say_so() {
    let mut app = App::default();
    app.import_menu.open("/h".into());
    assert!(screen(&app, 80, 24).contains("Looking for"));
    app.import_menu.apply_scan(Ok(vec![]));
    assert!(screen(&app, 80, 24).contains("No importable sessions found on this computer."));
    app.import_menu.apply_scan(Err("disk on fire".into()));
    assert!(screen(&app, 80, 24).contains("disk on fire"));
}

#[test]
fn a_space_in_the_search_is_typed_not_a_selection() {
    let mut m = menu();
    for c in "fix the".chars() {
        m.key(KeyKind::Char(c));
    }
    assert_eq!(m.query, "fix the");
    assert_eq!(m.selected_count(), 0);
    assert_eq!(m.visible().len(), 1);
    m.key(KeyKind::Right);
    assert_eq!(m.selected_count(), 1, "Right selects the matches");
}

#[test]
fn settings_rows_show_why_and_only_new_ones_can_be_picked() {
    let mut m = ImportMenu::default();
    m.open("/h".into());
    let cfg = |id: &str, state: &str, note: &str| ImportRow {
        agent: CONFIG_AGENT.into(),
        id: id.into(),
        title: format!("hook: {id}"),
        cwd_exists: true,
        imported: state != "new",
        note: Some(note.into()),
        state: Some(state.into()),
        ..ImportRow::default()
    };
    m.apply_scan(Ok(vec![
        cfg("Stop", "new", "matcher fires on shell"),
        cfg(
            "TeammateIdle",
            "skipped",
            "Forge has no `TeammateIdle` event yet",
        ),
    ]));
    m.agent = AgentFilter::Settings;
    m.key(KeyKind::Right);
    assert_eq!(m.selected_count(), 1, "the skipped row stays out");
    let mut app = App::default();
    app.import_menu = m;
    app.import_menu.cursor = 1;
    let text = screen(&app, 100, 14);
    assert!(text.contains("skipped"), "{text}");
    assert!(
        text.contains("Forge has no `TeammateIdle` event yet"),
        "{text}"
    );
    let ImportAction::Import(picks) = app.import_menu.key(KeyKind::Enter) else {
        panic!("expected an import");
    };
    assert_eq!(picks, [(CONFIG_AGENT.to_string(), "Stop".to_string())]);
}

#[test]
fn every_filter_draws_at_every_small_size() {
    let mut m = menu();
    let mut rows = m.rows.clone();
    rows.push(ImportRow {
        agent: CONFIG_AGENT.into(),
        id: "hook:1".into(),
        title: "hooks: a very long settings title 漢字 ".repeat(4),
        cwd_exists: true,
        note: Some("maps to a Forge hook ".repeat(8)),
        state: Some("new".into()),
        ..ImportRow::default()
    });
    m.apply_scan(Ok(rows));
    m.notify(Tone::Warn, "a long notice ".repeat(12));
    let mut app = App::default();
    for _ in 0..4 {
        m.key(KeyKind::Tab);
        m.key(KeyKind::Right);
        app.import_menu = m.clone();
        for w in 0..70u16 {
            for h in 0..14u16 {
                screen(&app, w, h);
            }
        }
    }
}

#[test]
fn picks_hidden_by_the_filter_are_counted_and_still_imported() {
    let mut app = App::default();
    app.import_menu = menu();
    app.import_menu.key(KeyKind::Char(' '));
    app.import_menu.key(KeyKind::Tab);
    app.import_menu.key(KeyKind::Tab);
    assert_eq!(app.import_menu.selected_count(), 1);
    assert_eq!(app.import_menu.hidden_selected_count(), 1);
    let s = screen(&app, 100, 30);
    assert!(s.contains("1 selected (1 hidden by filter)"), "{s}");
    match app.import_menu.key(KeyKind::Enter) {
        ImportAction::Import(p) => assert_eq!(p, vec![("claude".to_string(), "c1".to_string())]),
        other => panic!("{other:?}"),
    }
}
