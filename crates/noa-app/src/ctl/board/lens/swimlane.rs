//! The Swimlane lens, drawn as the shared roster.

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order: tree_order,
    key: no_keys,
    help: &[],
};

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    roster(board, &tree_workers(board), cols, rows, now)
}

#[cfg(test)]
mod tests {
    use super::super::fixture;
    use super::*;

    #[test]
    fn renders_every_line_at_the_pane_width() {
        fixture::assert_renders(Lens::Swimlane);
    }
}
