//! At 150 % text in the smallest window (720 × 640): what waits on a
//! person and its button stay in the list, the header keeps its title, the
//! help stays inside the window, the drawer takes the list's place, and the
//! timeline's tracks keep one scale.
//!
//! The text scale is read once per process, so the test runs itself again
//! in a child process with a 150 % appearance file.

use super::*;

const CHILD: &str = "NOA_DASHBOARD_LARGE_TEXT_CHILD";
const NAME: &str =
    "dashboard::tests::large_text::everything_fits_at_150_percent_in_the_smallest_window";
const SMALLEST: Size = Size::new(720.0, 640.0);

#[test]
fn everything_fits_at_150_percent_in_the_smallest_window() {
    if std::env::var_os(CHILD).is_none() {
        let dir =
            std::env::temp_dir().join(format!("agent-dashboard-large-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("appearance.json");
        std::fs::write(
            &settings,
            r#"{"schema_version":1,"appearance":"dark","font_scale":1.5,"density":"standard"}"#,
        )
        .unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--test-threads=1"])
            .env(CHILD, "1")
            .env("NOA_WIDGET_APPEARANCE_FILE", &settings)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    assert_eq!(crate::appearance::font(1.0), 1.5);
    let window = [0.0, 0.0, SMALLEST.width, SMALLEST.height];

    // The list: the header keeps its title on one band; every row shown,
    // its state and its button lie inside the list.
    let mut dashboard = Dashboard::new(Grouping::Orchestrator);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(SMALLEST, &mut text);
    let tree = &dashboard.tree;
    assert!(!tree.is_hidden(dashboard.header.band.title), "the title");
    let list = rect(tree, dashboard.registry.list.as_ref().unwrap().list);
    let mut shown = 0;
    for &(button, pane, _) in &dashboard.registry.row_actions {
        let row = dashboard.registry.rows.iter().find(|(_, p)| *p == pane);
        let row = row.unwrap().0;
        if tree.is_hidden(row) {
            continue;
        }
        shown += 1;
        assert!(inside(rect(tree, button), list), "{pane}'s button");
        assert!(inside(rect(tree, row), list), "{pane}'s row");
    }
    let attention = dashboard
        .feed
        .fleet
        .workers
        .iter()
        .filter(|w| w.needs_attention())
        .count();
    assert!(shown >= attention, "{shown} rows for {attention} waiting");

    // The help: inside the window, 閉じる in view.
    dashboard.dispatch(Event::Text("?".to_owned()), &mut text);
    dashboard.prepare(SMALLEST, &mut text);
    let (root, close) = dashboard.registry.help.expect("the help");
    assert!(inside(rect(&dashboard.tree, root), window), "the help");
    assert!(inside(rect(&dashboard.tree, close), window), "its 閉じる");
    key(&mut dashboard, &mut text, Key::Escape);

    // The drawer takes the list's place.
    let first = rows_of(&dashboard)[0];
    dashboard.set_detail(Some(first), &mut text);
    dashboard.prepare(SMALLEST, &mut text);
    let (root, close) = dashboard.registry.drawer.expect("the drawer");
    let drawer = rect(&dashboard.tree, root);
    assert!((drawer[2] - SMALLEST.width).abs() <= 0.5, "{drawer:?}");
    assert!(inside(drawer, window), "{drawer:?}");
    assert!(inside(rect(&dashboard.tree, close), window), "一覧に戻る");

    // The timeline: every track starts at one x and keeps some width.
    let mut dashboard = Dashboard::new(Grouping::Orchestrator).with_tab(Tab::Timeline);
    dashboard.prepare(SMALLEST, &mut text);
    let tree = &dashboard.tree;
    let tracks: Vec<[f32; 4]> = dashboard
        .registry
        .marks
        .iter()
        .filter(|(_, _, mark)| matches!(mark, Mark::Lane))
        .map(|(lane, ..)| rect(tree, tree.children(*lane)[1]))
        .collect();
    assert!(!tracks.is_empty());
    for track in &tracks {
        assert!((track[0] - tracks[0][0]).abs() <= 0.5, "{tracks:?}");
        assert!(track[2] >= 96.0, "{tracks:?}");
    }
}
