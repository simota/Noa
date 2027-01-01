use super::*;

const IN_THE_HISTORY: &str = "https://example.com/in-the-history";

fn fed(text: &str) -> Terminal {
    run_size(20, 3, text.as_bytes())
}

fn top_row(terminal: &Terminal) -> String {
    let row = terminal.active().visible_row(0).unwrap();
    let text: String = row.cells.iter().map(|cell| cell.ch).collect();
    text.trim_end().to_string()
}

fn repainted_viewer() -> Terminal {
    let linked = format!("\x1b]8;;{IN_THE_HISTORY}\x1b\\link\x1b]8;;\x1b\\");
    let mut viewer = fed(&format!("{linked}\r\nold 1\r\nold 2\r\nold 3\r\nold 4"));
    viewer.scroll_viewport_up(2);
    assert_eq!(top_row(&viewer), "link");
    let source = fed("\x1b]8;;https://example.com/on-the-screen\x1b\\new 8\r\nnew 9");
    viewer.repaint_and_keep_history(&mut Stream::new(), &source.synthetic_seed());
    viewer
}

#[test]
fn a_repaint_keeps_the_history_its_links_and_the_view() {
    let viewer = repainted_viewer();
    assert_eq!(top_row(&viewer), "link");
    let link = viewer.primary.absolute_row(0).unwrap().cells[0].hyperlink;
    assert_eq!(viewer.hyperlinks[link.unwrap().get()].uri, IN_THE_HISTORY);
    assert!(viewer.has_history_gap());
    assert_eq!(viewer.text_below_the_history_gap().unwrap(), "new 8\nnew 9\n");
}

#[test]
fn a_whole_history_takes_the_place_of_what_was_above_the_gap() {
    let mut viewer = repainted_viewer();
    Stream::new().feed(b"\r\nnew 10\r\nnew 11", &mut viewer);
    assert_eq!(
        viewer.text_below_the_history_gap().unwrap(),
        "new 8\nnew 9\nnew 10\nnew 11"
    );

    viewer.replace_history_above_the_gap("new 6\nnew 7\n", false);
    assert!(!viewer.has_history_gap());
    assert_eq!(
        viewer.scrollback_text().unwrap(),
        "new 6\nnew 7\nnew 8\nnew 9\nnew 10\nnew 11"
    );
}
