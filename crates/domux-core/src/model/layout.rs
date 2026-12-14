//! The tab's layout: binary splits with a direction and a ratio, panes as leaves, and the
//! solver that turns the tree into box rectangles, neighbouring boxes sharing one line.

use crate::ids::PaneId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A rectangle in screen cells. The renderer converts it to ratatui's `Rect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub fn right(&self) -> u16 {
        self.x + self.width
    }
    pub fn bottom(&self) -> u16 {
        self.y + self.height
    }
}

/// Cells two neighbouring boxes share. The spec assumed a blank cell between them (interface
/// spec assumption 18), and until MUX-60 the two borders touched with none, which still drew
/// two lines side by side. One shared cell draws a single line between two panes, and the
/// renderer joins the lines where they meet (decision record 0064).
pub const SHARED: u16 = 1;
/// The smallest box: one border row above and below one content row, or the columns for it.
pub const MIN_BOX: u16 = 3;

/// Which way the second child sits relative to the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SplitDir {
    /// Side by side: `second` is to the right of `first`.
    Right,
    /// Stacked: `second` is below `first`.
    Down,
}

/// A direction on the screen, for splits, focus moves and resizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl std::str::FromStr for Direction {
    type Err = String;
    fn from_str(s: &str) -> Result<Direction, String> {
        match s {
            "left" => Ok(Direction::Left),
            "right" => Ok(Direction::Right),
            "up" => Ok(Direction::Up),
            "down" => Ok(Direction::Down),
            other => Err(format!(
                "unknown direction {other:?}; expected left, right, up or down"
            )),
        }
    }
}

/// Which pane `pane.swap` trades places with: the one before or after in reading order, as
/// tmux's `swap-pane -U` and `-D` step, or the one focus would move to in a direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwapDir {
    Previous,
    Next,
    Left,
    Right,
    Up,
    Down,
}

impl std::str::FromStr for SwapDir {
    type Err = String;
    fn from_str(s: &str) -> Result<SwapDir, String> {
        match s {
            "previous" => Ok(SwapDir::Previous),
            "next" => Ok(SwapDir::Next),
            "left" => Ok(SwapDir::Left),
            "right" => Ok(SwapDir::Right),
            "up" => Ok(SwapDir::Up),
            "down" => Ok(SwapDir::Down),
            other => Err(format!(
                "unknown direction {other:?}; expected previous, next, left, right, up or down"
            )),
        }
    }
}

/// One terminal. `command`, `title` and `pid` are facts and are not persisted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pane {
    pub id: PaneId,
    /// The last known working directory: from OSC 7 when the shell reports it, otherwise
    /// from the process inspector. Resume spawns the shell here.
    pub cwd: PathBuf,
    /// The foreground command's name, from the process inspector.
    #[serde(skip)]
    pub command: Option<String>,
    /// The title from OSC 0 or 2.
    #[serde(skip)]
    pub title: Option<String>,
    #[serde(skip)]
    pub pid: Option<u32>,
    #[serde(skip)]
    pub copy_mode: bool,
    /// True while a program in the pane holds the passthrough keys. Only a machine's pane's copy
    /// sets it, from the tree; a local pane's claim is asked at the key press (decision 0054).
    #[serde(skip)]
    pub holds_keys: bool,
}

/// The leaf content. One variant on purpose: a non-terminal pane later is an added variant
/// (architecture spec section 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaneContent {
    Terminal(Pane),
}

impl PaneContent {
    pub fn pane(&self) -> &Pane {
        match self {
            PaneContent::Terminal(p) => p,
        }
    }
    pub fn pane_mut(&mut self) -> &mut Pane {
        match self {
            PaneContent::Terminal(p) => p,
        }
    }
}

/// Where a pane sits in its tab, as an agent row draws it in one cell (decision record 0076).
/// The filled part of the square is the pane itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneMark {
    /// The tab's only pane.
    Whole,
    /// The first of two panes side by side.
    Left,
    /// The second of two panes side by side.
    Right,
    /// The first of two panes one above the other.
    Top,
    /// The second of two panes one above the other.
    Bottom,
    /// One of three panes or more. One cell cannot draw an L shape, so every pane of such a
    /// tab draws the same mark.
    OneOfMany,
}

impl PaneMark {
    /// The mark's one cell.
    pub fn glyph(self) -> &'static str {
        match self {
            PaneMark::Whole => "■",
            PaneMark::Left => "◧",
            PaneMark::Right => "◨",
            PaneMark::Top => "⬒",
            PaneMark::Bottom => "⬓",
            PaneMark::OneOfMany => "◫",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum LayoutNode {
    Split {
        dir: SplitDir,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
    Leaf(PaneContent),
}

impl LayoutNode {
    pub fn leaf(pane: Pane) -> LayoutNode {
        LayoutNode::Leaf(PaneContent::Terminal(pane))
    }

    pub fn pane_ids(&self) -> Vec<PaneId> {
        self.panes().into_iter().map(|p| p.id.clone()).collect()
    }

    /// Every pane in reading order: first before second, recursively.
    pub fn panes(&self) -> Vec<&Pane> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a Pane>) {
        match self {
            LayoutNode::Leaf(c) => out.push(c.pane()),
            LayoutNode::Split { first, second, .. } => {
                first.collect(out);
                second.collect(out);
            }
        }
    }

    pub fn pane(&self, id: &PaneId) -> Option<&Pane> {
        self.panes().into_iter().find(|p| &p.id == id)
    }

    pub fn pane_mut(&mut self, id: &PaneId) -> Option<&mut Pane> {
        match self {
            LayoutNode::Leaf(c) => {
                if &c.pane().id == id {
                    Some(c.pane_mut())
                } else {
                    None
                }
            }
            LayoutNode::Split { first, second, .. } => {
                first.pane_mut(id).or_else(|| second.pane_mut(id))
            }
        }
    }

    pub fn contains(&self, id: &PaneId) -> bool {
        self.pane(id).is_some()
    }

    /// Where `id` sits in this layout, or `None` when the layout does not hold it. The layout
    /// and not the zoom: a zoomed pane keeps the mark of its place (decision record 0076).
    pub fn mark_of(&self, id: &PaneId) -> Option<PaneMark> {
        if !self.contains(id) {
            return None;
        }
        match self {
            LayoutNode::Leaf(_) => Some(PaneMark::Whole),
            LayoutNode::Split {
                dir, first, second, ..
            } if matches!(
                (&**first, &**second),
                (LayoutNode::Leaf(_), LayoutNode::Leaf(_))
            ) =>
            {
                let is_first = first.contains(id);
                Some(match (dir, is_first) {
                    (SplitDir::Right, true) => PaneMark::Left,
                    (SplitDir::Right, false) => PaneMark::Right,
                    (SplitDir::Down, true) => PaneMark::Top,
                    (SplitDir::Down, false) => PaneMark::Bottom,
                })
            }
            LayoutNode::Split { .. } => Some(PaneMark::OneOfMany),
        }
    }

    /// Replaces the leaf `target` with a split holding `target` and `new` at ratio 0.5.
    /// `Right` and `Down` put `new` second; `Left` and `Up` put it first. Returns false when
    /// `target` is not in the tree.
    pub fn split_leaf(&mut self, target: &PaneId, dir: Direction, new: Pane) -> bool {
        match self {
            LayoutNode::Leaf(c) if &c.pane().id == target => {
                let existing = std::mem::replace(self, LayoutNode::leaf(new.clone()));
                let fresh = LayoutNode::leaf(new);
                let (split_dir, first, second) = match dir {
                    Direction::Right => (SplitDir::Right, existing, fresh),
                    Direction::Left => (SplitDir::Right, fresh, existing),
                    Direction::Down => (SplitDir::Down, existing, fresh),
                    Direction::Up => (SplitDir::Down, fresh, existing),
                };
                *self = LayoutNode::Split {
                    dir: split_dir,
                    ratio: 0.5,
                    first: Box::new(first),
                    second: Box::new(second),
                };
                true
            }
            LayoutNode::Leaf(_) => false,
            LayoutNode::Split { first, second, .. } => {
                first.split_leaf(target, dir, new.clone()) || second.split_leaf(target, dir, new)
            }
        }
    }

    /// Removes the leaf `target`; its sibling takes the split's place. The last leaf cannot
    /// be removed (a tab always has a pane); the caller closes the tab instead.
    pub fn remove_leaf(&mut self, target: &PaneId) -> Option<Pane> {
        match self {
            LayoutNode::Leaf(_) => None,
            LayoutNode::Split { first, second, .. } => {
                if let LayoutNode::Leaf(c) = &**first {
                    if &c.pane().id == target {
                        let removed = c.pane().clone();
                        let keep =
                            std::mem::replace(&mut **second, LayoutNode::leaf(removed.clone()));
                        *self = keep;
                        return Some(removed);
                    }
                }
                if let LayoutNode::Leaf(c) = &**second {
                    if &c.pane().id == target {
                        let removed = c.pane().clone();
                        let keep =
                            std::mem::replace(&mut **first, LayoutNode::leaf(removed.clone()));
                        *self = keep;
                        return Some(removed);
                    }
                }
                first
                    .remove_leaf(target)
                    .or_else(|| second.remove_leaf(target))
            }
        }
    }

    /// Trades the places of leaves `a` and `b`. Every split keeps its direction and ratio, so
    /// each pane takes the box the other had. Returns false, and changes nothing, when either
    /// pane is not in the tree.
    pub fn swap_leaves(&mut self, a: &PaneId, b: &PaneId) -> bool {
        let (Some(at_a), Some(at_b)) = (self.content(a).cloned(), self.content(b).cloned()) else {
            return false;
        };
        self.replace_leaves(a, &at_b, b, &at_a);
        true
    }

    fn content(&self, id: &PaneId) -> Option<&PaneContent> {
        match self {
            LayoutNode::Leaf(c) => (&c.pane().id == id).then_some(c),
            LayoutNode::Split { first, second, .. } => {
                first.content(id).or_else(|| second.content(id))
            }
        }
    }

    /// Puts `for_a` where `a` is and `for_b` where `b` is, in one pass, so the leaf written
    /// first is never mistaken for the one still to be written.
    fn replace_leaves(&mut self, a: &PaneId, for_a: &PaneContent, b: &PaneId, for_b: &PaneContent) {
        match self {
            LayoutNode::Leaf(c) => {
                if &c.pane().id == a {
                    *c = for_a.clone();
                } else if &c.pane().id == b {
                    *c = for_b.clone();
                }
            }
            LayoutNode::Split { first, second, .. } => {
                first.replace_leaves(a, for_a, b, for_b);
                second.replace_leaves(a, for_a, b, for_b);
            }
        }
    }

    /// Moves the boundary nearest to `target` in the axis of `dir` by `cells`, so that the
    /// boundary moves towards `dir`. Returns false when no ancestor split has that axis.
    pub fn resize(&mut self, target: &PaneId, dir: Direction, cells: u16, area: Rect) -> bool {
        self.resize_in(target, dir, cells, area) == Some(true)
    }

    fn resize_in(
        &mut self,
        target: &PaneId,
        dir: Direction,
        cells: u16,
        area: Rect,
    ) -> Option<bool> {
        match self {
            LayoutNode::Leaf(c) => {
                if &c.pane().id == target {
                    Some(false)
                } else {
                    None
                }
            }
            LayoutNode::Split {
                dir: split,
                ratio,
                first,
                second,
            } => {
                let (first_area, second_area) = split_areas(*split, *ratio, area);
                let found_first = first.resize_in(target, dir, cells, first_area);
                let found_second = if found_first.is_none() {
                    second.resize_in(target, dir, cells, second_area)
                } else {
                    None
                };
                let handled = found_first.or(found_second)?;
                if handled {
                    return Some(true);
                }
                let axis_matches = matches!(
                    (*split, dir),
                    (SplitDir::Right, Direction::Left | Direction::Right)
                        | (SplitDir::Down, Direction::Up | Direction::Down)
                );
                if !axis_matches {
                    return Some(false);
                }
                let total = match split {
                    SplitDir::Right => area.width,
                    SplitDir::Down => area.height,
                }
                .saturating_add(SHARED) as f32;
                // Both children need MIN_BOX out of `total`, so below 2 * MIN_BOX there is no
                // legal ratio and the boundary genuinely cannot move. Refusing is honest;
                // widening the clamp would place a box below MIN_BOX.
                if total < 2.0 * MIN_BOX as f32 {
                    return Some(false);
                }
                let towards_second = matches!(dir, Direction::Right | Direction::Down);
                let delta = cells as f32 / total;
                let mut next = if towards_second {
                    *ratio + delta
                } else {
                    *ratio - delta
                };
                let min = MIN_BOX as f32 / total;
                next = next.clamp(min, 1.0 - min);
                *ratio = next;
                Some(true)
            }
        }
    }
}

/// Splits `area` into the two child areas, which share their facing edge: the last column of
/// the first is the first column of the second, or the same for rows.
fn split_areas(dir: SplitDir, ratio: f32, area: Rect) -> (Rect, Rect) {
    let (along, start) = match dir {
        SplitDir::Right => (area.width, area.x),
        SplitDir::Down => (area.height, area.y),
    };
    // The shared cell counts once for each child, so the two lengths add up to one more than
    // the area's. An empty area has no edge to share and gives two empty children.
    let usable = if along == 0 { 0 } else { along + SHARED };
    let first = ((usable as f32) * ratio).round().clamp(0.0, usable as f32) as u16;
    let second = usable - first;
    let second_start = (start + first).saturating_sub(SHARED).max(start);
    match dir {
        SplitDir::Right => (
            Rect {
                width: first,
                ..area
            },
            Rect {
                x: second_start,
                width: second,
                ..area
            },
        ),
        SplitDir::Down => (
            Rect {
                height: first,
                ..area
            },
            Rect {
                y: second_start,
                height: second,
                ..area
            },
        ),
    }
}

/// The box rectangle of every pane, in reading order. With `zoomed` set, only that pane is
/// returned and it takes the whole area.
pub fn solve(node: &LayoutNode, area: Rect, zoomed: Option<&PaneId>) -> Vec<(PaneId, Rect)> {
    if let Some(z) = zoomed {
        if node.contains(z) {
            return vec![(z.clone(), area)];
        }
    }
    let mut out = Vec::new();
    solve_into(node, area, &mut out);
    out
}

fn solve_into(node: &LayoutNode, area: Rect, out: &mut Vec<(PaneId, Rect)>) {
    match node {
        LayoutNode::Leaf(c) => out.push((c.pane().id.clone(), area)),
        LayoutNode::Split {
            dir,
            ratio,
            first,
            second,
        } => {
            let (a, b) = split_areas(*dir, *ratio, area);
            solve_into(first, a, out);
            solve_into(second, b, out);
        }
    }
}

/// The pane next to `from` in `dir`: among panes whose edge faces `from`, the nearest one. Two
/// neighbours share their facing edge, so a pane that faces `from` starts on `from`'s last
/// cell, and two panes that share only a corner do not face each other. Distance ranks first so focus never skips a column or a row; among panes at
/// the same distance the one whose extent on the other axis overlaps `from` most wins, and
/// among panes tied on both the earliest in reading order wins.
pub fn neighbour_by_geometry(
    rects: &[(PaneId, Rect)],
    from: &PaneId,
    dir: Direction,
) -> Option<PaneId> {
    let (_, me) = rects.iter().find(|(id, _)| id == from)?;
    let mut best: Option<(&PaneId, i32, i32)> = None; // (id, overlap, distance)
    for (id, r) in rects {
        if id == from {
            continue;
        }
        let shared = SHARED as i32;
        let (distance, overlap) = match dir {
            Direction::Left => (
                me.x as i32 - (r.right() as i32 - shared),
                overlap_1d(me.y, me.bottom(), r.y, r.bottom()),
            ),
            Direction::Right => (
                r.x as i32 - (me.right() as i32 - shared),
                overlap_1d(me.y, me.bottom(), r.y, r.bottom()),
            ),
            Direction::Up => (
                me.y as i32 - (r.bottom() as i32 - shared),
                overlap_1d(me.x, me.right(), r.x, r.right()),
            ),
            Direction::Down => (
                r.y as i32 - (me.bottom() as i32 - shared),
                overlap_1d(me.x, me.right(), r.x, r.right()),
            ),
        };
        // The shared line is not an overlap: two panes that meet at a corner share one cell of
        // it and face nothing of each other.
        let (facing, overlap) = (distance >= 0, overlap - shared);
        if !facing || overlap <= 0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, o, d)) => distance < d || (distance == d && overlap > o),
        };
        if better {
            best = Some((id, overlap, distance));
        }
    }
    best.map(|(id, _, _)| id.clone())
}

/// The pane `from` trades places with. `Previous` and `Next` step through reading order and
/// wrap at the ends, as tmux's `swap-pane -U` and `-D` do. A direction answers with the pane
/// focus would move to, measured on the whole layout: a zoom hides the other panes, and a
/// swap clears it. `None` when `from` is alone, at that edge, or not in the tree.
pub fn swap_partner(node: &LayoutNode, from: &PaneId, dir: SwapDir, area: Rect) -> Option<PaneId> {
    let towards = match dir {
        SwapDir::Previous | SwapDir::Next => {
            let ids = node.pane_ids();
            let at = ids.iter().position(|id| id == from)?;
            if ids.len() < 2 {
                return None;
            }
            let step = if dir == SwapDir::Next {
                1
            } else {
                ids.len() - 1
            };
            return Some(ids[(at + step) % ids.len()].clone());
        }
        SwapDir::Left => Direction::Left,
        SwapDir::Right => Direction::Right,
        SwapDir::Up => Direction::Up,
        SwapDir::Down => Direction::Down,
    };
    neighbour_by_geometry(&solve(node, area, None), from, towards)
}

fn overlap_1d(a0: u16, a1: u16, b0: u16, b1: u16) -> i32 {
    (a1.min(b1) as i32) - (a0.max(b0) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn pane(id: &str) -> Pane {
        Pane {
            id: PaneId(id.to_string()),
            cwd: PathBuf::from("/tmp"),
            command: None,
            title: None,
            pid: None,
            copy_mode: false,
            holds_keys: false,
        }
    }

    fn split(dir: SplitDir, first: LayoutNode, second: LayoutNode) -> LayoutNode {
        LayoutNode::Split {
            dir,
            ratio: 0.5,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    fn leaf(id: &str) -> LayoutNode {
        LayoutNode::leaf(pane(id))
    }

    fn mark(tree: &LayoutNode, id: &str) -> Option<PaneMark> {
        tree.mark_of(&PaneId(id.to_string()))
    }

    #[test]
    fn pane_mark_is_whole_for_a_tab_of_one_pane() {
        assert_eq!(mark(&leaf("p_0001"), "p_0001"), Some(PaneMark::Whole));
    }

    #[test]
    fn pane_mark_is_left_and_right_for_a_tab_split_side_by_side() {
        let tree = split(SplitDir::Right, leaf("p_0001"), leaf("p_0002"));
        assert_eq!(mark(&tree, "p_0001"), Some(PaneMark::Left));
        assert_eq!(mark(&tree, "p_0002"), Some(PaneMark::Right));
    }

    #[test]
    fn pane_mark_is_top_and_bottom_for_a_tab_split_one_above_the_other() {
        let tree = split(SplitDir::Down, leaf("p_0001"), leaf("p_0002"));
        assert_eq!(mark(&tree, "p_0001"), Some(PaneMark::Top));
        assert_eq!(mark(&tree, "p_0002"), Some(PaneMark::Bottom));
    }

    #[test]
    fn pane_mark_is_one_of_many_for_every_pane_of_three_or_more() {
        let tree = split(
            SplitDir::Right,
            leaf("p_0001"),
            split(SplitDir::Down, leaf("p_0002"), leaf("p_0003")),
        );
        for id in ["p_0001", "p_0002", "p_0003"] {
            assert_eq!(mark(&tree, id), Some(PaneMark::OneOfMany), "{id}");
        }
    }

    #[test]
    fn pane_mark_is_absent_for_a_pane_the_layout_does_not_hold() {
        let tree = split(SplitDir::Right, leaf("p_0001"), leaf("p_0002"));
        assert_eq!(mark(&tree, "p_0009"), None);
        assert_eq!(mark(&leaf("p_0001"), "p_0009"), None);
    }

    #[test]
    fn pane_mark_glyphs_are_one_cell_each_and_all_different() {
        let all = [
            PaneMark::Whole,
            PaneMark::Left,
            PaneMark::Right,
            PaneMark::Top,
            PaneMark::Bottom,
            PaneMark::OneOfMany,
        ];
        let glyphs: Vec<&str> = all.iter().map(|m| m.glyph()).collect();
        assert_eq!(glyphs, vec!["■", "◧", "◨", "⬒", "⬓", "◫"]);
        for g in &glyphs {
            assert_eq!(crate::text::display_width(g), 1, "{g}");
        }
    }

    fn area() -> Rect {
        Rect {
            x: 0,
            y: 1,
            width: 40,
            height: 9,
        }
    }

    #[test]
    fn one_leaf_fills_the_area() {
        let tree = LayoutNode::leaf(pane("p_0001"));
        let rects = solve(&tree, area(), None);
        assert_eq!(
            rects,
            vec![(
                PaneId("p_0001".into()),
                Rect {
                    x: 0,
                    y: 1,
                    width: 40,
                    height: 9
                }
            )]
        );
    }

    #[test]
    fn split_right_places_the_new_pane_on_the_right_edge_to_edge() {
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        assert!(tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002")));
        let rects = solve(&tree, area(), None);
        // The two boxes share column 20, so 41 columns between them: 21 rounds up for the
        // first and the second takes 20.
        assert_eq!(
            rects[0],
            (
                PaneId("p_0001".into()),
                Rect {
                    x: 0,
                    y: 1,
                    width: 21,
                    height: 9
                }
            )
        );
        assert_eq!(
            rects[1],
            (
                PaneId("p_0002".into()),
                Rect {
                    x: 20,
                    y: 1,
                    width: 20,
                    height: 9
                }
            )
        );
    }

    #[test]
    fn split_down_stacks_and_split_left_inserts_before() {
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Down, pane("p_0002"));
        let rects = solve(&tree, area(), None);
        // 9 rows and the shared one counted twice is 10, five each, meeting on row 5.
        assert_eq!(
            rects[0].1,
            Rect {
                x: 0,
                y: 1,
                width: 40,
                height: 5
            }
        );
        assert_eq!(
            rects[1].1,
            Rect {
                x: 0,
                y: 5,
                width: 40,
                height: 5
            }
        );
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Left, pane("p_0003"));
        assert_eq!(
            tree.pane_ids(),
            vec![
                PaneId("p_0003".into()),
                PaneId("p_0001".into()),
                PaneId("p_0002".into())
            ]
        );
    }

    #[test]
    fn zoomed_pane_takes_the_whole_area() {
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        let rects = solve(&tree, area(), Some(&PaneId("p_0002".into())));
        assert_eq!(rects, vec![(PaneId("p_0002".into()), area())]);
    }

    #[test]
    fn remove_leaf_collapses_the_split_and_gives_the_sibling_the_space() {
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        let removed = tree.remove_leaf(&PaneId("p_0001".into())).expect("removed");
        assert_eq!(removed.id, PaneId("p_0001".into()));
        assert_eq!(
            solve(&tree, area(), None),
            vec![(PaneId("p_0002".into()), area())]
        );
        assert!(
            tree.remove_leaf(&PaneId("p_0002".into())).is_none(),
            "the last leaf cannot be removed"
        );
    }

    #[test]
    fn resize_moves_the_nearest_boundary_by_cells() {
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        assert!(tree.resize(&PaneId("p_0001".into()), Direction::Right, 2, area()));
        let rects = solve(&tree, area(), None);
        // Two columns more than the 21 and 20 an even split gives, which share one.
        assert_eq!(rects[0].1.width, 23);
        assert_eq!(rects[1].1.width, 18);
        assert!(tree.resize(&PaneId("p_0002".into()), Direction::Left, 4, area()));
        let rects = solve(&tree, area(), None);
        assert_eq!(rects[0].1.width, 19);
        // A vertical resize with no stacked ancestor does nothing and says so.
        assert!(!tree.resize(&PaneId("p_0001".into()), Direction::Up, 1, area()));
    }

    #[test]
    fn resize_never_shrinks_a_pane_below_three_cells() {
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        for _ in 0..30 {
            tree.resize(&PaneId("p_0001".into()), Direction::Right, 2, area());
        }
        let rects = solve(&tree, area(), None);
        assert!(rects[1].1.width >= 3, "{rects:?}");
    }

    #[test]
    fn resize_refuses_when_the_split_is_too_small_for_two_boxes() {
        // The split's own axis plus the shared cell is what the two children share, and each
        // needs MIN_BOX, so below 2 * MIN_BOX no ratio is legal and the resize is refused.
        for height in 0..2 * MIN_BOX - SHARED {
            let mut tree = LayoutNode::leaf(pane("p_0001"));
            tree.split_leaf(&PaneId("p_0001".into()), Direction::Down, pane("p_0002"));
            let small = Rect {
                x: 0,
                y: 0,
                width: 40,
                height,
            };
            assert!(
                !tree.resize(&PaneId("p_0001".into()), Direction::Down, 1, small),
                "a height of {height} has no room for two boxes"
            );
        }
        let mut wide = LayoutNode::leaf(pane("p_0001"));
        wide.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        assert!(!wide.resize(
            &PaneId("p_0001".into()),
            Direction::Right,
            1,
            Rect {
                x: 0,
                y: 0,
                width: 4,
                height: 9
            }
        ));

        // 5 is the first size that fits two 3-cell boxes sharing a row.
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Down, pane("p_0002"));
        let fits = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 5,
        };
        assert!(tree.resize(&PaneId("p_0001".into()), Direction::Down, 1, fits));
        let rects = solve(&tree, fits, None);
        assert_eq!(rects[0].1.height, 3);
        assert_eq!(rects[1].1.height, 3);
    }

    #[test]
    fn neighbour_by_geometry_prefers_the_nearest_pane_over_a_larger_overlap() {
        // Split(Right, p1, Split(Right, Split(Down, p2, p4), p3)) over {0, 1, 40, 9} gives
        // p1 {0,1,21,9}, p2 {20,1,11,5}, p4 {20,5,11,5}, p3 {30,1,10,9}, in that reading order,
        // each pair of neighbours sharing a line.
        // Every pane in the right two columns faces p1, so p3 is the largest overlap from p1
        // (9 rows against 4) and the first candidate in order from p3's own left. Both times
        // the right answer is the middle column, one cell away, not p3's tall column.
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        tree.split_leaf(&PaneId("p_0002".into()), Direction::Right, pane("p_0003"));
        tree.split_leaf(&PaneId("p_0002".into()), Direction::Down, pane("p_0004"));
        let rects = solve(&tree, area(), None);
        let left = PaneId("p_0001".into());

        // Ranking by overlap first answers p3 here, two columns away.
        assert_eq!(
            neighbour_by_geometry(&rects, &left, Direction::Right),
            Some(PaneId("p_0002".into()))
        );
        // Ranking by overlap first answers p1; taking the first facing candidate also
        // answers p1, since p1 comes before p2 in reading order.
        assert_eq!(
            neighbour_by_geometry(&rects, &PaneId("p_0003".into()), Direction::Left),
            Some(PaneId("p_0002".into()))
        );
        assert_eq!(
            neighbour_by_geometry(&rects, &PaneId("p_0002".into()), Direction::Down),
            Some(PaneId("p_0004".into()))
        );
        assert_eq!(neighbour_by_geometry(&rects, &left, Direction::Left), None);
    }

    /// Neighbours share their facing line, so they face across it; two panes that meet only at
    /// a corner of it do not (decision record 0064).
    #[test]
    fn neighbours_face_across_the_line_they_share_and_not_across_a_corner() {
        // p1 | p2 over {0,1,40,9}, each split down in half: four boxes meeting at one cell,
        // where p1 and p4, and p2 and p3, share nothing but that corner.
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Down, pane("p_0003"));
        tree.split_leaf(&PaneId("p_0002".into()), Direction::Down, pane("p_0004"));
        let rects = solve(&tree, area(), None);
        let p = |id: &str| PaneId(id.into());
        assert_eq!(
            neighbour_by_geometry(&rects, &p("p_0001"), Direction::Right),
            Some(p("p_0002"))
        );
        assert_eq!(
            neighbour_by_geometry(&rects, &p("p_0004"), Direction::Left),
            Some(p("p_0003")),
            "p1 meets p4 only at the corner"
        );
        assert_eq!(
            neighbour_by_geometry(&rects, &p("p_0001"), Direction::Down),
            Some(p("p_0003"))
        );
        assert_eq!(
            neighbour_by_geometry(&rects, &p("p_0003"), Direction::Up),
            Some(p("p_0001"))
        );
        assert_eq!(
            neighbour_by_geometry(&rects, &p("p_0003"), Direction::Right),
            Some(p("p_0004"))
        );
        assert_eq!(
            neighbour_by_geometry(&rects, &p("p_0003"), Direction::Down),
            None
        );
    }

    /// `p_0001 | (p_0002 / p_0003)` over `area()`, with the side-by-side split moved off 0.5
    /// so a swap that rebuilt a split instead of trading two leaves would show in the widths:
    /// p1 {0,1,25,9}, p2 {24,1,16,5}, p3 {24,5,16,5}.
    fn wide_left_and_a_stacked_right() -> LayoutNode {
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0002"));
        tree.split_leaf(&PaneId("p_0002".into()), Direction::Down, pane("p_0003"));
        assert!(tree.resize(&PaneId("p_0001".into()), Direction::Right, 4, area()));
        tree
    }

    #[test]
    fn swap_leaves_trades_the_two_boxes_and_keeps_every_split() {
        let mut tree = wide_left_and_a_stacked_right();
        assert!(tree.swap_leaves(&PaneId("p_0001".into()), &PaneId("p_0003".into())));
        assert_eq!(
            solve(&tree, area(), None),
            vec![
                (
                    PaneId("p_0003".into()),
                    Rect {
                        x: 0,
                        y: 1,
                        width: 25,
                        height: 9
                    }
                ),
                (
                    PaneId("p_0002".into()),
                    Rect {
                        x: 24,
                        y: 1,
                        width: 16,
                        height: 5
                    }
                ),
                (
                    PaneId("p_0001".into()),
                    Rect {
                        x: 24,
                        y: 5,
                        width: 16,
                        height: 5
                    }
                ),
            ]
        );
    }

    #[test]
    fn swap_leaves_changes_nothing_when_a_pane_is_not_in_the_tree() {
        let mut tree = wide_left_and_a_stacked_right();
        let before = tree.clone();
        assert!(!tree.swap_leaves(&PaneId("p_0001".into()), &PaneId("p_0009".into())));
        assert!(!tree.swap_leaves(&PaneId("p_0009".into()), &PaneId("p_0001".into())));
        assert_eq!(tree, before);
    }

    #[test]
    fn swap_partner_steps_through_reading_order_and_wraps_at_both_ends() {
        let tree = wide_left_and_a_stacked_right();
        let partner =
            |from: &str, dir| swap_partner(&tree, &PaneId(from.into()), dir, area()).map(|p| p.0);
        assert_eq!(partner("p_0001", SwapDir::Next).as_deref(), Some("p_0002"));
        assert_eq!(partner("p_0002", SwapDir::Next).as_deref(), Some("p_0003"));
        assert_eq!(partner("p_0003", SwapDir::Next).as_deref(), Some("p_0001"));
        assert_eq!(
            partner("p_0001", SwapDir::Previous).as_deref(),
            Some("p_0003")
        );
        assert_eq!(
            partner("p_0003", SwapDir::Previous).as_deref(),
            Some("p_0002")
        );
        assert_eq!(partner("p_0009", SwapDir::Next), None, "not in the tree");

        let alone = LayoutNode::leaf(pane("p_0001"));
        for dir in [SwapDir::Next, SwapDir::Previous] {
            assert_eq!(
                swap_partner(&alone, &PaneId("p_0001".into()), dir, area()),
                None,
                "a pane on its own has nothing to trade places with"
            );
        }
    }

    #[test]
    fn swap_partner_by_direction_is_the_pane_focus_would_move_to() {
        let tree = wide_left_and_a_stacked_right();
        let partner =
            |from: &str, dir| swap_partner(&tree, &PaneId(from.into()), dir, area()).map(|p| p.0);
        // p2 overlaps p1 by five rows and p3 by four, so right of p1 is p2.
        assert_eq!(partner("p_0001", SwapDir::Right).as_deref(), Some("p_0002"));
        assert_eq!(partner("p_0003", SwapDir::Left).as_deref(), Some("p_0001"));
        assert_eq!(partner("p_0002", SwapDir::Down).as_deref(), Some("p_0003"));
        assert_eq!(partner("p_0003", SwapDir::Up).as_deref(), Some("p_0002"));
        assert_eq!(partner("p_0001", SwapDir::Left), None, "the left edge");
        assert_eq!(partner("p_0002", SwapDir::Up), None, "the top edge");
    }

    #[test]
    fn swap_dir_parses_the_six_names_an_action_writes() {
        for (s, dir) in [
            ("previous", SwapDir::Previous),
            ("next", SwapDir::Next),
            ("left", SwapDir::Left),
            ("right", SwapDir::Right),
            ("up", SwapDir::Up),
            ("down", SwapDir::Down),
        ] {
            assert_eq!(s.parse::<SwapDir>(), Ok(dir));
        }
        assert_eq!(
            "sideways".parse::<SwapDir>(),
            Err(
                "unknown direction \"sideways\"; expected previous, next, left, right, up or down"
                    .to_string()
            )
        );
    }

    #[test]
    fn neighbour_by_geometry_prefers_the_largest_overlap_at_the_same_distance() {
        // Split(Right, Split(Down, Split(Down, p2, p4), p1), p3) over {0, 1, 40, 9} gives
        // p2 {0,1,20,2}, p4 {0,4,20,1}, p1 {0,6,20,4}, p3 {21,1,19,9}, in that reading order.
        // All three left panes face p3 one cell away, so distance cannot separate them and
        // the tie-break decides: p1 overlaps 4 rows against p2's 2 and p4's 1, even though
        // p2 comes first in reading order.
        let mut tree = LayoutNode::leaf(pane("p_0001"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Right, pane("p_0003"));
        tree.split_leaf(&PaneId("p_0001".into()), Direction::Up, pane("p_0002"));
        tree.split_leaf(&PaneId("p_0002".into()), Direction::Down, pane("p_0004"));
        let rects = solve(&tree, area(), None);
        assert_eq!(
            neighbour_by_geometry(&rects, &PaneId("p_0003".into()), Direction::Left),
            Some(PaneId("p_0001".into()))
        );
    }
}
