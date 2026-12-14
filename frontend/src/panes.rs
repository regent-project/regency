//! Boxes of tabs, split and resized like an editor's (the raw REPL's
//! outputs): the layout as data. A layout is a tree whose leaves are boxes
//! holding tabs and whose inner nodes split their area in two.

use serde::{Deserialize, Serialize};

/// What a tab shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pane {
    /// Whatever is picked in the results' list (replaced by the next pick).
    Preview,
    /// One host's outputs over the session.
    Host(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dir {
    /// Side by side.
    Row,
    /// One above the other.
    Column,
}

/// Where something is dropped on a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: u32,
    pub tabs: Vec<Pane>,
    pub active: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Node {
    Split {
        id: u32,
        dir: Dir,
        /// The first part's share, 0.1 to 0.9.
        ratio: f64,
        first: Box<Node>,
        second: Box<Node>,
    },
    Group(Group),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub root: Node,
    next_id: u32,
}

/// Smallest box that may still be split, in pixels.
pub const MIN_SPLIT_WIDTH: f64 = 200.0;
pub const MIN_SPLIT_HEIGHT: f64 = 120.0;

/// The zone under the pointer at (`x`, `y`) in a box of `width` × `height`:
/// the outer quarter of each side splits, the middle adds a tab. A box too
/// small to split only takes tabs.
pub fn zone_at(x: f64, y: f64, width: f64, height: f64) -> Zone {
    let (fx, fy) = (x / width.max(1.0), y / height.max(1.0));
    let mut sides = [
        (fx, Zone::Left),
        (1.0 - fx, Zone::Right),
        (fy, Zone::Top),
        (1.0 - fy, Zone::Bottom),
    ];
    sides.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (distance, zone) in sides {
        if distance >= 0.25 {
            break;
        }
        let fits = match zone {
            Zone::Left | Zone::Right => width >= MIN_SPLIT_WIDTH,
            _ => height >= MIN_SPLIT_HEIGHT,
        };
        if fits {
            return zone;
        }
    }
    Zone::Center
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            root: Node::Group(Group {
                id: 0,
                tabs: vec![Pane::Preview],
                active: 0,
            }),
            next_id: 1,
        }
    }
}

impl Layout {
    fn fresh_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id - 1
    }

    pub fn groups(&self) -> Vec<&Group> {
        fn walk<'a>(node: &'a Node, out: &mut Vec<&'a Group>) {
            match node {
                Node::Group(group) => out.push(group),
                Node::Split {
                    id: _,
                    dir: _,
                    ratio: _,
                    first,
                    second,
                } => {
                    walk(first, out);
                    walk(second, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    fn group_mut(&mut self, id: u32) -> Option<&mut Group> {
        fn walk(node: &mut Node, id: u32) -> Option<&mut Group> {
            match node {
                Node::Group(group) => (group.id == id).then_some(group),
                Node::Split {
                    id: _,
                    dir: _,
                    ratio: _,
                    first,
                    second,
                } => walk(first, id).or_else(|| walk(second, id)),
            }
        }
        walk(&mut self.root, id)
    }

    pub fn activate(&mut self, group: u32, index: usize) {
        if let Some(g) = self.group_mut(group)
            && index < g.tabs.len()
        {
            g.active = index;
        }
    }

    /// Shows the preview: its tab made active, put back in the first box
    /// when it was closed.
    pub fn reveal_preview(&mut self) {
        let found = self.groups().iter().find_map(|g| {
            g.tabs
                .iter()
                .position(|t| *t == Pane::Preview)
                .map(|i| (g.id, i))
        });
        match found {
            Some((group, index)) => self.activate(group, index),
            None => {
                let first = self.groups()[0].id;
                if let Some(g) = self.group_mut(first) {
                    g.tabs.insert(0, Pane::Preview);
                    g.active = 0;
                }
            }
        }
    }

    /// Opens `pane` dropped on box `group` at `zone`: a new tab there (or
    /// the existing one in that box made active), or a new box beside it.
    pub fn drop_pane(&mut self, group: u32, zone: Zone, pane: Pane) {
        if zone == Zone::Center {
            if let Some(g) = self.group_mut(group) {
                match g.tabs.iter().position(|t| *t == pane) {
                    Some(i) => g.active = i,
                    None => {
                        g.tabs.push(pane);
                        g.active = g.tabs.len() - 1;
                    }
                }
            }
            return;
        }
        let (dir, before) = match zone {
            Zone::Left => (Dir::Row, true),
            Zone::Right => (Dir::Row, false),
            Zone::Top => (Dir::Column, true),
            Zone::Bottom | Zone::Center => (Dir::Column, false),
        };
        let new_group = Node::Group(Group {
            id: self.fresh_id(),
            tabs: vec![pane],
            active: 0,
        });
        let split_id = self.fresh_id();
        fn replace(node: &mut Node, group: u32, with: &mut dyn FnMut(Node) -> Node) -> bool {
            match node {
                Node::Group(g) if g.id == group => {
                    let old = std::mem::replace(
                        node,
                        Node::Group(Group {
                            id: u32::MAX,
                            tabs: Vec::new(),
                            active: 0,
                        }),
                    );
                    *node = with(old);
                    true
                }
                Node::Group(_) => false,
                Node::Split {
                    id: _,
                    dir: _,
                    ratio: _,
                    first,
                    second,
                } => replace(first, group, with) || replace(second, group, with),
            }
        }
        let mut new_group = Some(new_group);
        replace(&mut self.root, group, &mut |old| {
            let added = new_group.take().expect("replaced once");
            let (first, second) = if before { (added, old) } else { (old, added) };
            Node::Split {
                id: split_id,
                dir,
                ratio: 0.5,
                first: Box::new(first),
                second: Box::new(second),
            }
        });
    }

    /// Moves tab `index` of box `from` onto box `to` at `zone`. Dropping a
    /// box's only tab beside that same box changes nothing.
    pub fn move_tab(&mut self, from: u32, index: usize, to: u32, zone: Zone) {
        let Some((pane, alone)) = self
            .groups()
            .iter()
            .find(|g| g.id == from)
            .and_then(|g| g.tabs.get(index).map(|p| (p.clone(), g.tabs.len() == 1)))
        else {
            return;
        };
        if from == to && (zone == Zone::Center || alone) {
            self.activate(from, index);
            return;
        }
        if let Some(g) = self.group_mut(from) {
            g.tabs.remove(index);
            if g.active > index || g.active >= g.tabs.len() {
                g.active = g.active.saturating_sub(1);
            }
        }
        self.drop_pane(to, zone, pane);
        self.prune();
    }

    /// Closes tab `index` of box `group`; an empty box goes and its
    /// neighbour takes the room. The last box stays (with the preview).
    pub fn close_tab(&mut self, group: u32, index: usize) {
        if let Some(g) = self.group_mut(group)
            && index < g.tabs.len()
        {
            g.tabs.remove(index);
            if g.active > index || g.active >= g.tabs.len() {
                g.active = g.active.saturating_sub(1);
            }
        }
        self.prune();
    }

    /// Removes empty boxes (a split left with one part becomes that part).
    fn prune(&mut self) {
        fn walk(node: Node) -> Option<Node> {
            match node {
                Node::Group(g) if g.tabs.is_empty() => None,
                Node::Group(g) => Some(Node::Group(g)),
                Node::Split {
                    id,
                    dir,
                    ratio,
                    first,
                    second,
                } => match (walk(*first), walk(*second)) {
                    (Some(a), Some(b)) => Some(Node::Split {
                        id,
                        dir,
                        ratio,
                        first: Box::new(a),
                        second: Box::new(b),
                    }),
                    (Some(one), None) | (None, Some(one)) => Some(one),
                    (None, None) => None,
                },
            }
        }
        let root = std::mem::replace(&mut self.root, Layout::default().root);
        match walk(root) {
            Some(root) => self.root = root,
            None => *self = Layout::default(),
        }
    }

    pub fn ratio(&self, split: u32) -> Option<f64> {
        fn walk(node: &Node, split: u32) -> Option<f64> {
            match node {
                Node::Group(_) => None,
                Node::Split {
                    id,
                    dir: _,
                    ratio,
                    first,
                    second,
                } => {
                    if *id == split {
                        Some(*ratio)
                    } else {
                        walk(first, split).or_else(|| walk(second, split))
                    }
                }
            }
        }
        walk(&self.root, split)
    }

    pub fn active_of(&self, group: u32) -> Option<usize> {
        self.groups()
            .iter()
            .find(|g| g.id == group)
            .map(|g| g.active)
    }

    /// The tree without sizes and active tabs: what changes the boxes and
    /// tabs drawn (resizing or switching tabs does not).
    pub fn shape(&self) -> Node {
        fn walk(node: &Node) -> Node {
            match node {
                Node::Group(g) => Node::Group(Group {
                    id: g.id,
                    tabs: g.tabs.clone(),
                    active: 0,
                }),
                Node::Split {
                    id,
                    dir,
                    ratio: _,
                    first,
                    second,
                } => Node::Split {
                    id: *id,
                    dir: *dir,
                    ratio: 0.5,
                    first: Box::new(walk(first)),
                    second: Box::new(walk(second)),
                },
            }
        }
        walk(&self.root)
    }

    pub fn set_ratio(&mut self, split: u32, value: f64) {
        fn walk(node: &mut Node, split: u32, value: f64) {
            if let Node::Split {
                id,
                dir: _,
                ratio,
                first,
                second,
            } = node
            {
                if *id == split {
                    *ratio = value.clamp(0.1, 0.9);
                } else {
                    walk(first, split, value);
                    walk(second, split, value);
                }
            }
        }
        walk(&mut self.root, split, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> Pane {
        Pane::Host(name.into())
    }

    fn tabs_of(layout: &Layout) -> Vec<Vec<Pane>> {
        layout.groups().iter().map(|g| g.tabs.clone()).collect()
    }

    #[test]
    fn zones_follow_the_pointer_and_the_size() {
        assert_eq!(zone_at(200.0, 150.0, 400.0, 300.0), Zone::Center);
        assert_eq!(zone_at(20.0, 150.0, 400.0, 300.0), Zone::Left);
        assert_eq!(zone_at(390.0, 150.0, 400.0, 300.0), Zone::Right);
        assert_eq!(zone_at(200.0, 10.0, 400.0, 300.0), Zone::Top);
        assert_eq!(zone_at(200.0, 290.0, 400.0, 300.0), Zone::Bottom);
        // too narrow to split side by side: the nearest side that fits
        assert_eq!(zone_at(5.0, 290.0, 150.0, 300.0), Zone::Bottom);
        assert_eq!(zone_at(5.0, 150.0, 150.0, 300.0), Zone::Center);
        assert_eq!(zone_at(200.0, 5.0, 400.0, 100.0), Zone::Center);
    }

    #[test]
    fn dropping_in_the_middle_adds_a_tab_once() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Center, host("a"));
        layout.drop_pane(0, Zone::Center, host("a"));
        assert_eq!(tabs_of(&layout), vec![vec![Pane::Preview, host("a")]]);
        assert_eq!(layout.groups()[0].active, 1);
    }

    #[test]
    fn dropping_on_a_side_splits_in_that_direction() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Left, host("a"));
        let Node::Split {
            id: _,
            dir,
            ratio: _,
            first,
            second: _,
        } = &layout.root
        else {
            panic!("not split")
        };
        assert_eq!(*dir, Dir::Row);
        assert!(matches!(&**first, Node::Group(g) if g.tabs == vec![host("a")]));
        let b = layout.groups()[0].id;
        layout.drop_pane(b, Zone::Bottom, host("b"));
        assert_eq!(
            tabs_of(&layout),
            vec![vec![host("a")], vec![host("b")], vec![Pane::Preview]]
        );
    }

    #[test]
    fn closing_the_last_tab_of_a_box_gives_its_room_to_the_neighbour() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Right, host("a"));
        let a = layout.groups()[1].id;
        layout.close_tab(a, 0);
        assert_eq!(layout.root, Layout::default().root);
        // the last box closed: back to the preview
        layout.close_tab(0, 0);
        assert_eq!(tabs_of(&layout), vec![vec![Pane::Preview]]);
    }

    #[test]
    fn tabs_move_between_boxes() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Center, host("a"));
        layout.drop_pane(0, Zone::Right, host("b"));
        let b = layout.groups()[1].id;
        layout.move_tab(0, 1, b, Zone::Center);
        assert_eq!(
            tabs_of(&layout),
            vec![vec![Pane::Preview], vec![host("b"), host("a")]]
        );
        assert_eq!(layout.groups()[1].active, 1);
        // the only tab of a box, dropped beside itself: nothing changes
        let before = layout.clone();
        layout.move_tab(0, 0, 0, Zone::Left);
        assert_eq!(layout, before);
        // a box emptied by a move goes away
        layout.move_tab(0, 0, b, Zone::Top);
        assert_eq!(
            tabs_of(&layout),
            vec![vec![Pane::Preview], vec![host("b"), host("a")]]
        );
    }

    #[test]
    fn a_tab_moved_beside_its_own_box_splits_it() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Center, host("a"));
        layout.move_tab(0, 1, 0, Zone::Bottom);
        assert_eq!(tabs_of(&layout), vec![vec![Pane::Preview], vec![host("a")]]);
    }

    #[test]
    fn the_preview_comes_back_in_the_first_box() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Center, host("a"));
        layout.close_tab(0, 0);
        assert_eq!(tabs_of(&layout), vec![vec![host("a")]]);
        layout.reveal_preview();
        assert_eq!(tabs_of(&layout), vec![vec![Pane::Preview, host("a")]]);
        assert_eq!(layout.groups()[0].active, 0);
    }

    #[test]
    fn ratios_stay_within_bounds() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Right, host("a"));
        let Node::Split {
            id,
            dir: _,
            ratio: _,
            first: _,
            second: _,
        } = &layout.root
        else {
            panic!("not split")
        };
        layout.set_ratio(*id, 0.02);
        let Node::Split {
            id: _,
            dir: _,
            ratio,
            first: _,
            second: _,
        } = &layout.root
        else {
            panic!("not split")
        };
        assert_eq!(*ratio, 0.1);
    }

    #[test]
    fn a_layout_survives_serde() {
        let mut layout = Layout::default();
        layout.drop_pane(0, Zone::Top, host("a"));
        let text = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<Layout>(&text).unwrap(), layout);
    }
}
