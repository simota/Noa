use super::hit_test::{horizontal_divider_hit, vertical_divider_hit};
use super::layout::{clamp_pane_extent_to_min_floor, first_extent, split_bounds};
use super::types::{
    DIVIDER_WIDTH_PX, Direction, MIN_PANE_SIZE_PX, PaneId, Point, Rect, SplitOrientation,
    SplitTree, normalized_ratio,
};

pub(super) const RESIZE_LAYOUT_BOUNDS: Rect = Rect::new(0, 0, 1001, 1001);

/// Stable target captured when a split divider drag starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitResizeDrag {
    path: Vec<ChildSide>,
    bounds: Rect,
    orientation: SplitOrientation,
}

/// Move the nearest matching split boundary in `direction` from `focused`.
///
/// The stored split ratio is adjusted by `step` pixels in the fixed pure-layout
/// coordinate space. App wiring can call this without constructing a window;
/// layout-driven terminal and pty resizing remains a separate batch operation.
pub fn resize_split(tree: &mut SplitTree, focused: PaneId, direction: Direction, step: u32) {
    if let Some(change) = stepped_split_ratio(tree, focused, direction, step) {
        change.apply_to(tree);
    }
}

pub fn stepped_split_ratio(
    tree: &SplitTree,
    focused: PaneId,
    direction: Direction,
    step: u32,
) -> Option<SplitRatio> {
    if step == 0 {
        return None;
    }

    let mut path = Vec::new();
    let target =
        find_resize_target(tree, focused, direction, RESIZE_LAYOUT_BOUNDS, &mut path).target?;
    let SplitTree::Split {
        orientation, ratio, ..
    } = split_node_at_path(tree, &target.path)?
    else {
        return None;
    };
    let available = split_available(target.bounds, *orientation);
    let ratio = resized_ratio(*ratio, available, target.grow_first, step)?;
    Some(SplitRatio {
        path: target.path,
        ratio,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct SplitRatio {
    pub path: Vec<ChildSide>,
    pub ratio: f32,
}

impl SplitRatio {
    pub fn apply_to(&self, tree: &mut SplitTree) {
        if let Some(SplitTree::Split { ratio, .. }) = split_node_at_path_mut(tree, &self.path) {
            *ratio = self.ratio;
        }
    }
}

pub fn same_splits_at_any_ratio(one: &SplitTree, other: &SplitTree) -> bool {
    match (one, other) {
        (SplitTree::Leaf { pane: one }, SplitTree::Leaf { pane: other }) => one == other,
        (
            SplitTree::Split {
                orientation: one,
                first: one_first,
                second: one_second,
                ..
            },
            SplitTree::Split {
                orientation: other,
                first: other_first,
                second: other_second,
                ..
            },
        ) => {
            one == other
                && same_splits_at_any_ratio(one_first, other_first)
                && same_splits_at_any_ratio(one_second, other_second)
        }
        _ => false,
    }
}

impl SplitResizeDrag {
    pub fn in_tree(self, tree: &SplitTree, tree_bounds: Rect) -> Option<Self> {
        let mut bounds = tree_bounds;
        let mut node = tree;
        for side in &self.path {
            let SplitTree::Split {
                orientation,
                ratio,
                first,
                second,
            } = node
            else {
                return None;
            };
            let (first_bounds, second_bounds) = split_bounds(bounds, *orientation, *ratio);
            (node, bounds) = match side {
                ChildSide::First => (first, first_bounds),
                ChildSide::Second => (second, second_bounds),
            };
        }
        match node {
            SplitTree::Split { orientation, .. } if *orientation == self.orientation => {
                Some(Self { bounds, ..self })
            }
            SplitTree::Split { .. } | SplitTree::Leaf { .. } => None,
        }
    }

    pub fn ratio_at(&self, point: Point) -> Option<SplitRatio> {
        let available = split_available(self.bounds, self.orientation);
        let requested = dragged_first_extent(self.bounds, self.orientation, point);
        Some(SplitRatio {
            path: self.path.clone(),
            ratio: ratio_for_first_extent(requested, available)?,
        })
    }

    pub fn divider_at(&self, point: Point) -> Option<Rect> {
        let ratio = self.ratio_at(point)?.ratio;
        let (first, _) = split_bounds(self.bounds, self.orientation, ratio);
        Some(match self.orientation {
            SplitOrientation::Horizontal => {
                Rect::new(first.x + first.w, first.y, DIVIDER_WIDTH_PX, first.h)
            }
            SplitOrientation::Vertical => {
                Rect::new(first.x, first.y + first.h, first.w, DIVIDER_WIDTH_PX)
            }
        })
    }
}

/// Find the split boundary under `point` that can be resized by dragging.
pub fn split_resize_drag_target_at_point(
    tree: &SplitTree,
    bounds: Rect,
    point: Point,
) -> Option<SplitResizeDrag> {
    let mut path = Vec::new();
    split_resize_drag_target_in_tree(tree, bounds, point, &mut path)
}

/// Resize a captured split drag target so its divider follows `point`.
pub fn resize_split_to_drag_point(tree: &mut SplitTree, drag: &SplitResizeDrag, point: Point) {
    let Some(SplitTree::Split { orientation, .. }) = split_node_at_path(tree, &drag.path) else {
        return;
    };
    if *orientation != drag.orientation {
        return;
    }
    if let Some(change) = drag.ratio_at(point) {
        change.apply_to(tree);
    }
}

fn split_resize_drag_target_in_tree(
    tree: &SplitTree,
    bounds: Rect,
    point: Point,
    path: &mut Vec<ChildSide>,
) -> Option<SplitResizeDrag> {
    let SplitTree::Split {
        orientation,
        ratio,
        first,
        second,
    } = tree
    else {
        return None;
    };

    let (first_bounds, second_bounds) = split_bounds(bounds, *orientation, *ratio);
    let current_hit = match orientation {
        SplitOrientation::Horizontal => vertical_divider_hit(first_bounds, second_bounds, point),
        SplitOrientation::Vertical => horizontal_divider_hit(first_bounds, second_bounds, point),
    };
    if current_hit {
        return Some(SplitResizeDrag {
            path: path.to_vec(),
            bounds,
            orientation: *orientation,
        });
    }

    path.push(ChildSide::First);
    let first_hit = split_resize_drag_target_in_tree(first, first_bounds, point, path);
    path.pop();
    if first_hit.is_some() {
        return first_hit;
    }

    path.push(ChildSide::Second);
    let second_hit = split_resize_drag_target_in_tree(second, second_bounds, point, path);
    path.pop();
    second_hit
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildSide {
    First,
    Second,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResizeTarget {
    path: Vec<ChildSide>,
    bounds: Rect,
    grow_first: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResizeSearch {
    contains_focused: bool,
    target: Option<ResizeTarget>,
}

fn find_resize_target(
    tree: &SplitTree,
    focused: PaneId,
    direction: Direction,
    bounds: Rect,
    path: &mut Vec<ChildSide>,
) -> ResizeSearch {
    match tree {
        SplitTree::Leaf { pane } => ResizeSearch {
            contains_focused: *pane == focused,
            target: None,
        },
        SplitTree::Split {
            orientation,
            ratio,
            first,
            second,
        } => {
            let (first_bounds, second_bounds) = split_bounds(bounds, *orientation, *ratio);

            path.push(ChildSide::First);
            let first_search = find_resize_target(first, focused, direction, first_bounds, path);
            path.pop();
            if first_search.contains_focused {
                return ResizeSearch {
                    contains_focused: true,
                    target: first_search.target.or_else(|| {
                        resize_target_for_current(
                            path,
                            bounds,
                            *orientation,
                            ChildSide::First,
                            direction,
                        )
                    }),
                };
            }

            path.push(ChildSide::Second);
            let second_search = find_resize_target(second, focused, direction, second_bounds, path);
            path.pop();
            if second_search.contains_focused {
                return ResizeSearch {
                    contains_focused: true,
                    target: second_search.target.or_else(|| {
                        resize_target_for_current(
                            path,
                            bounds,
                            *orientation,
                            ChildSide::Second,
                            direction,
                        )
                    }),
                };
            }

            ResizeSearch {
                contains_focused: false,
                target: None,
            }
        }
    }
}

fn resize_target_for_current(
    path: &[ChildSide],
    bounds: Rect,
    orientation: SplitOrientation,
    side: ChildSide,
    direction: Direction,
) -> Option<ResizeTarget> {
    let grow_first = match (orientation, side, direction) {
        (SplitOrientation::Horizontal, ChildSide::First, Direction::Right)
        | (SplitOrientation::Vertical, ChildSide::First, Direction::Down) => true,
        (SplitOrientation::Horizontal, ChildSide::Second, Direction::Left)
        | (SplitOrientation::Vertical, ChildSide::Second, Direction::Up) => false,
        _ => return None,
    };

    Some(ResizeTarget {
        path: path.to_vec(),
        bounds,
        grow_first,
    })
}

fn split_node_at_path<'a>(tree: &'a SplitTree, path: &[ChildSide]) -> Option<&'a SplitTree> {
    let mut current = tree;
    for side in path {
        let SplitTree::Split { first, second, .. } = current else {
            return None;
        };
        current = match side {
            ChildSide::First => first,
            ChildSide::Second => second,
        };
    }
    matches!(current, SplitTree::Split { .. }).then_some(current)
}

fn split_node_at_path_mut<'a>(
    tree: &'a mut SplitTree,
    path: &[ChildSide],
) -> Option<&'a mut SplitTree> {
    let mut current = tree;
    for side in path {
        let SplitTree::Split { first, second, .. } = current else {
            return None;
        };
        current = match side {
            ChildSide::First => first,
            ChildSide::Second => second,
        };
    }
    matches!(current, SplitTree::Split { .. }).then_some(current)
}

pub fn set_split_ratio(
    tree: &mut SplitTree,
    bounds: Rect,
    path: &[ChildSide],
    ratio: f32,
) -> Option<bool> {
    let (mut node, mut bounds) = (tree, bounds);
    for side in path {
        let SplitTree::Split {
            orientation,
            ratio,
            first,
            second,
        } = node
        else {
            return None;
        };
        let (first_bounds, second_bounds) = split_bounds(bounds, *orientation, *ratio);
        (node, bounds) = match side {
            ChildSide::First => (&mut **first, first_bounds),
            ChildSide::Second => (&mut **second, second_bounds),
        };
    }
    let SplitTree::Split {
        orientation,
        ratio: current,
        ..
    } = node
    else {
        return None;
    };
    let available = split_available(bounds, *orientation);
    if *current == ratio || available < MIN_PANE_SIZE_PX.saturating_mul(2) {
        return Some(false);
    }
    let least = MIN_PANE_SIZE_PX as f32 / available as f32;
    let kept = normalized_ratio(ratio).clamp(least, 1.0 - least);
    let changed = *current != kept;
    *current = kept;
    Some(changed)
}

fn split_available(bounds: Rect, orientation: SplitOrientation) -> u32 {
    match orientation {
        SplitOrientation::Horizontal => bounds.w.saturating_sub(DIVIDER_WIDTH_PX),
        SplitOrientation::Vertical => bounds.h.saturating_sub(DIVIDER_WIDTH_PX),
    }
}

fn resized_ratio(ratio: f32, available: u32, grow_first: bool, step: u32) -> Option<f32> {
    if available < MIN_PANE_SIZE_PX.saturating_mul(2) {
        return None;
    }

    let current = first_extent(available, ratio);
    let resized = if grow_first {
        current.saturating_add(step)
    } else {
        current.saturating_sub(step)
    };
    let clamped = clamp_pane_extent_to_min_floor(resized, available);

    Some((clamped as f32) / (available as f32))
}

fn dragged_first_extent(bounds: Rect, orientation: SplitOrientation, point: Point) -> u32 {
    match orientation {
        SplitOrientation::Horizontal => point.x.saturating_sub(bounds.x),
        SplitOrientation::Vertical => point.y.saturating_sub(bounds.y),
    }
}

fn ratio_for_first_extent(extent: u32, available: u32) -> Option<f32> {
    if available < MIN_PANE_SIZE_PX.saturating_mul(2) {
        return None;
    }

    let clamped = clamp_pane_extent_to_min_floor(extent.min(available), available);
    Some((clamped as f32) / (available as f32))
}
