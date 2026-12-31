//! Binary tiling in postorder. A leaf and its parent can be removed without
//! disturbing the sibling subtree. Neither traversal nor destruction uses the
//! call stack, even when every new client splits the same tile.

mod solve;

pub(super) use self::solve::Cut;
use super::{Direction, Layer, Layout, Mode, Ratio, Target};
use crate::WindowId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitEdit {
    Rotate,
    CycleRatio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

impl Axis {
    fn other(self) -> Self {
        match self {
            Self::X => Self::Y,
            Self::Y => Self::X,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Node {
    Leaf(WindowId),
    Fork(Axis, Ratio),
}

impl Node {
    fn window(&self) -> Option<WindowId> {
        match self {
            Self::Leaf(id) => Some(*id),
            Self::Fork(..) => None,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Tree {
    nodes: Vec<Node>,
    pub(super) focus: Option<WindowId>,
    // A divider grab belongs to a particular fork, not just its coordinates.
    pub(super) revision: u64,
}

impl Tree {
    fn index(&self, window: WindowId) -> Option<usize> {
        self.nodes.iter().position(|n| n.window() == Some(window))
    }

    // Skip the following subtree if this is the leading child. For the
    // trailing child the very next node is already the parent.
    fn parent(&self, root: usize) -> Option<usize> {
        let mut siblings = 0_usize;
        for (i, node) in self.nodes.iter().enumerate().skip(root + 1) {
            match node {
                Node::Leaf(_) => siblings += 1,
                // The parent consumes our root and either zero following
                // siblings (trailing child) or one complete right subtree.
                Node::Fork(..) if siblings <= 1 => return Some(i),
                Node::Fork(..) => siblings -= 1,
            }
        }
        None
    }

    fn start(&self, root: usize) -> usize {
        let mut remaining = 1;
        for i in (0..=root).rev() {
            match self.nodes[i] {
                Node::Fork(..) => remaining += 1,
                Node::Leaf(_) => remaining -= 1,
            }
            if remaining == 0 {
                return i;
            }
        }
        unreachable!("complete subtree")
    }

    /// The first ancestor with a live sibling is the split the user sees.
    fn visible_parent(
        &self,
        leaf: usize,
        mut visible: impl FnMut(WindowId) -> bool,
    ) -> Option<(usize, bool)> {
        let mut start = leaf;
        let mut end = leaf;
        while let Some(parent) = self.parent(end) {
            let trailing = parent == end + 1;
            let sibling = if trailing {
                let boundary = start;
                start = self.start(boundary - 1);
                start..boundary
            } else {
                end + 1..parent
            };
            if self.nodes[sibling]
                .iter()
                .filter_map(Node::window)
                .any(&mut visible)
            {
                return Some((parent, trailing));
            }
            end = parent;
        }
        None
    }

    // While the two leaves are still siblings, split around both. Otherwise
    // closing the child would collapse the new, possibly edited, divider
    // instead of the dormant one. A moved child is an ordinary leaf again.
    fn branch(&self, index: usize, terminal: Option<WindowId>) -> usize {
        if let Some(terminal) = terminal
            && index != 0
            && self.nodes[index - 1].window() == Some(terminal)
            && matches!(self.nodes.get(index + 1), Some(Node::Fork(..)))
        {
            index + 1
        } else {
            index
        }
    }

    fn divide(&mut self, index: usize, id: WindowId, axis: Axis, after: bool) {
        self.nodes.splice(
            index + 1..index + 1,
            [Node::Leaf(id), Node::Fork(axis, Ratio::default())],
        );
        if !after {
            let start = self.start(index);
            self.nodes[start..=index + 1].rotate_right(1);
        }
        self.revision += 1;
    }

    pub(super) fn insert_replacement(&mut self, terminal: WindowId, child: WindowId) {
        let index = self.index(terminal).expect("terminal has a leaf");
        self.divide(index, child, Axis::X, true);
    }

    pub(super) fn insert(
        &mut self,
        window: WindowId,
        terminal: impl FnOnce(WindowId) -> Option<WindowId>,
    ) {
        let Some(index) = self
            .focus
            .and_then(|w| self.index(w))
            .or_else(|| self.nodes.iter().rposition(|n| matches!(n, Node::Leaf(_))))
        else {
            self.nodes.push(Node::Leaf(window));
            return;
        };
        let index = self.branch(index, terminal(self.nodes[index].window().unwrap()));
        let axis = match self.parent(index).map(|i| self.nodes[i]) {
            Some(Node::Fork(axis, _)) => axis.other(),
            _ => Axis::X,
        };
        self.divide(index, window, axis, true);
    }

    fn detach(&mut self, index: usize) {
        if let Some(parent) = self.parent(index) {
            self.nodes.remove(parent);
        }
        self.nodes.remove(index);
    }

    pub(super) fn remove(&mut self, window: WindowId) {
        let index = self.index(window).expect("member has a leaf");
        self.detach(index);
        self.revision += 1;
        if self.focus == Some(window) {
            self.focus = self.nodes[index..]
                .iter()
                .chain(self.nodes[..index].iter().rev())
                .find_map(Node::window);
        }
    }

    pub(super) fn place(&mut self, window: WindowId, target: Target, terminal: Option<WindowId>) {
        self.detach(self.index(window).expect("source leaf"));
        let index = self.index(target.window).expect("destination leaf");
        let index = self.branch(index, terminal);
        let (axis, after) = match target.direction {
            Direction::Left => (Axis::X, false),
            Direction::Right => (Axis::X, true),
            Direction::Up => (Axis::Y, false),
            Direction::Down => (Axis::Y, true),
        };
        self.divide(index, window, axis, after);
    }

    pub(super) fn swap(&mut self, a: WindowId, b: WindowId) -> bool {
        let (Some(a), Some(b)) = (self.index(a), self.index(b)) else {
            return false;
        };
        self.nodes.swap(a, b);
        self.revision += 1;
        true
    }

    pub(super) fn set_ratio(&mut self, index: usize, ratio: Ratio) -> bool {
        let Some(Node::Fork(_, current)) = self.nodes.get_mut(index) else {
            return false;
        };
        *current = ratio;
        self.revision += 1;
        true
    }
}

impl Layout {
    pub(crate) fn edit_split(
        &mut self,
        window: WindowId,
        edit: SplitEdit,
        mut visible: impl FnMut(WindowId) -> bool,
    ) -> bool {
        if self.mode != Mode::Split || self.layer(window) != Some(Layer::Tile) || !visible(window) {
            return false;
        }
        let leaf = self.split.index(window).expect("active tile");
        let Some((index, trailing)) = self
            .split
            .visible_parent(leaf, |id| self.tiled(id) && visible(id))
        else {
            return false;
        };
        let Node::Fork(axis, ratio) = &mut self.split.nodes[index] else {
            unreachable!("parent is a fork")
        };
        match edit {
            SplitEdit::Rotate => *axis = axis.other(),
            SplitEdit::CycleRatio => {
                // The stored ratio is the leading share, but the shortcut
                // always grows the focused side first.
                let share = |mut r: Ratio| {
                    if trailing {
                        r.numerator = r.denominator - r.numerator;
                    }
                    r
                };
                *ratio = share(share(*ratio).next_preset());
            }
        }
        self.split.focus = Some(window);
        self.split.revision += 1;
        true
    }
}
