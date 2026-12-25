use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use crate::pen::Pen;

/// The most combining scalars one cell keeps. A further mark is dropped and
/// the checkpoint is declined.
pub const MAX_COMBINING_MARKS: usize = 32;

/// Terminals that can hold clusters of two or more marks at the same time.
/// Each claims a slot on its first such cluster and frees it when it is
/// dropped or reset. The table grows as slots are claimed.
const CLUSTER_SLOTS: usize = 4096;

/// Nodes one terminal may hold. Each node holds one mark and its
/// predecessor, so a cluster that grows by one mark adds one node and equal
/// clusters of the same terminal share their nodes. A terminal that fills its
/// own store sweeps the nodes no cell names; other terminals are unaffected.
const MAX_CLUSTER_NODES: usize = 4096;

/// A cell's marks in one word: 0 for none, a scalar for a single mark, or,
/// with the top bit set, a slot and a node of that slot's store. No scalar
/// has the top bit.
const REFERENCE: u32 = 1 << 31;
const NODE_BITS: u32 = 12;

#[derive(Clone, Copy)]
struct Node {
    parent: Option<u16>,
    mark: char,
    /// The marks in this node's chain, itself included.
    depth: u16,
}

#[derive(Default)]
struct Store {
    nodes: Vec<Node>,
    index: HashMap<(Option<u16>, char), u16>,
    /// Swept nodes, ready for reuse.
    free: Vec<u16>,
}

impl Store {
    /// The node for `mark` after `parent`, added if there is room.
    fn intern(&mut self, parent: Option<u16>, mark: char) -> Option<u16> {
        if let Some(&id) = self.index.get(&(parent, mark)) {
            return Some(id);
        }
        let depth = parent.map_or(1, |parent| self.nodes[usize::from(parent)].depth + 1);
        let node = Node {
            parent,
            mark,
            depth,
        };
        let id = if let Some(id) = self.free.pop() {
            self.nodes[usize::from(id)] = node;
            id
        } else {
            if self.nodes.len() >= MAX_CLUSTER_NODES {
                return None;
            }
            let id = u16::try_from(self.nodes.len()).ok()?;
            self.nodes.push(node);
            id
        };
        self.index.insert((parent, mark), id);
        Some(id)
    }

    /// Frees every node no chain in `live` passes through. Returns how many
    /// nodes are free for reuse.
    fn sweep(&mut self, live: impl Iterator<Item = u16>) -> usize {
        let mut used = vec![false; self.nodes.len()];
        for id in live {
            let mut next = Some(id);
            while let Some(id) = next {
                match used.get_mut(usize::from(id)) {
                    Some(seen) if !*seen => *seen = true,
                    // The rest of the chain is marked already.
                    _ => break,
                }
                next = self.nodes[usize::from(id)].parent;
            }
        }
        self.index.retain(|_, id| used[usize::from(*id)]);
        self.free = (0..self.nodes.len())
            .filter(|&id| !used[id])
            .filter_map(|id| u16::try_from(id).ok())
            .collect();
        self.free.len()
    }

    fn depth(&self, id: u16) -> usize {
        self.nodes
            .get(usize::from(id))
            .map_or(0, |node| usize::from(node.depth))
    }

    /// The marks of the chain ending at `id`, in the order they were printed.
    /// A node this store does not have yields none.
    fn marks(&self, id: u16) -> Vec<char> {
        let mut marks = Vec::with_capacity(self.depth(id));
        let mut next = Some(id);
        while let Some(id) = next {
            let Some(node) = self.nodes.get(usize::from(id)) else {
                return Vec::new();
            };
            marks.push(node.mark);
            next = node.parent;
        }
        marks.reverse();
        marks
    }
}

/// The store of each claimed slot, so a reference can be read from a cell
/// alone. Lock order: this table, then a store; never both held at once.
#[derive(Default)]
struct Slots {
    stores: Vec<Option<Arc<Mutex<Store>>>>,
    /// Freed slots, the one freed longest ago first.
    free: VecDeque<usize>,
}

impl Slots {
    fn claim(&mut self, store: Arc<Mutex<Store>>) -> Option<usize> {
        if self.stores.len() < CLUSTER_SLOTS && self.free.len() < 64 {
            self.stores.push(Some(store));
            return Some(self.stores.len() - 1);
        }
        let slot = self.free.pop_front()?;
        self.stores[slot] = Some(store);
        Some(slot)
    }
}

fn slots() -> MutexGuard<'static, Slots> {
    static SLOTS: OnceLock<Mutex<Slots>> = OnceLock::new();
    SLOTS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn locked(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One terminal's clusters of two or more marks. It claims a slot on the
/// first one; dropping it, as a reset or the end of the terminal does, frees
/// the slot and every node. A cell copied out of its terminal must not be read
/// after the terminal is gone or has executed more input: a reference into a
/// freed slot or a swept node shows no marks, or those of a later cluster.
#[derive(Default)]
pub(crate) struct Overflow {
    claimed: Option<(usize, Arc<Mutex<Store>>)>,
}

impl std::fmt::Debug for Overflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overflow")
            .field("slot", &self.claimed.as_ref().map(|(slot, _)| *slot))
            .finish()
    }
}

impl Overflow {
    /// This terminal's slot and store, claimed now if needed. `None` when
    /// every slot is held by another live terminal.
    fn claim(&mut self) -> Option<(usize, Arc<Mutex<Store>>)> {
        if self.claimed.is_none() {
            let store = Arc::new(Mutex::new(Store::default()));
            let slot = slots().claim(Arc::clone(&store))?;
            self.claimed = Some((slot, store));
        }
        self.claimed
            .as_ref()
            .map(|(slot, store)| (*slot, Arc::clone(store)))
    }

    /// Frees the nodes none of `cells` names. Returns whether that made
    /// enough room for the next sweep to be far away: a screen that keeps the
    /// store nearly full must not cause a sweep on every mark.
    pub(crate) fn sweep<'a>(&mut self, cells: impl Iterator<Item = &'a Cell>) -> bool {
        let Some((slot, store)) = &self.claimed else {
            return false;
        };
        let live = cells.filter_map(|cell| match referenced(cell.3) {
            Some((from, id)) if from == *slot => Some(id),
            _ => None,
        });
        locked(store).sweep(live) >= MAX_CLUSTER_NODES / 4
    }
}

impl Drop for Overflow {
    fn drop(&mut self) {
        if let Some((slot, _)) = self.claimed.take() {
            let mut table = slots();
            table.stores[slot] = None;
            table.free.push_back(slot);
        }
    }
}

fn reference(slot: usize, id: u16) -> u32 {
    let slot = u32::try_from(slot).expect("a slot index fits in u32");
    REFERENCE | (slot << NODE_BITS) | u32::from(id)
}

/// The slot and node a cell's mark word names, if it is a reference.
fn referenced(marks: u32) -> Option<(usize, u16)> {
    if marks & REFERENCE == 0 {
        return None;
    }
    let code = marks & !REFERENCE;
    let node = u16::try_from(code & ((1 << NODE_BITS) - 1)).ok()?;
    let slot = usize::try_from(code >> NODE_BITS).ok()?;
    Some((slot, node))
}

/// The marks a reference names, in printed order.
fn cluster_marks(slot: usize, id: u16) -> Vec<char> {
    let store = slots().stores.get(slot).cloned().flatten();
    store.map_or_else(Vec::new, |store| locked(&store).marks(id))
}

/// A base scalar, its place in a wide pair, its pen and its combining marks.
#[derive(Debug, Copy, Clone)]
pub struct Cell(char, Occupancy, Pen, u32);

impl Cell {
    /// The marks after the base when the cell holds a reference.
    fn cluster(&self) -> Option<Vec<char>> {
        let (slot, id) = referenced(self.3)?;
        Some(cluster_marks(slot, id))
    }
}

/// Cells of different terminals refer to different stores, so a cell with a
/// reference compares and hashes by the marks it names.
impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        if (self.0, self.1, self.2) != (other.0, other.1, other.2) {
            return false;
        }
        if self.3 == other.3 {
            return true;
        }
        match (self.cluster(), other.cluster()) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        }
    }
}

impl Eq for Cell {}

impl Hash for Cell {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        self.1.hash(state);
        self.2.hash(state);
        match self.cluster() {
            Some(marks) => {
                true.hash(state);
                marks.hash(state);
            }
            None => {
                false.hash(state);
                self.3.hash(state);
            }
        }
    }
}

/// What became of a combining mark.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Combined {
    Kept,
    /// The cluster already holds `MAX_COMBINING_MARKS`, or no slot is free.
    Dropped,
    /// The terminal's store has no node left; a sweep may free some.
    StoreFull,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Occupancy {
    Single,
    WideHead,
    WideTail,
}

impl Occupancy {
    pub(crate) fn width(&self) -> u8 {
        match self {
            Occupancy::Single => 1,
            Occupancy::WideHead => 2,
            Occupancy::WideTail => 0,
        }
    }
}

impl Cell {
    pub(crate) fn new(ch: char, occupancy: Occupancy, pen: Pen) -> Self {
        Cell(ch, occupancy, pen, 0)
    }

    /// An erased cell. As in xterm.js it has the pen's background, not its
    /// other attributes: inverse or underline would show without a glyph.
    pub(crate) fn blank(pen: Pen) -> Self {
        let pen = pen.background_only();
        Self::new('\0', Occupancy::Single, pen)
    }

    pub(crate) fn is_default(&self) -> bool {
        self.0 == '\0' && self.3 == 0 && self.1 == Occupancy::Single && self.2.is_default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0 == '\0' && self.3 == 0
    }

    pub(crate) fn glyph(&self) -> char {
        self.0
    }

    pub(crate) fn with_glyph(mut self, glyph: char) -> Self {
        self.0 = glyph;
        self
    }

    pub fn char(&self) -> char {
        if self.0 == '\0' { ' ' } else { self.0 }
    }

    pub fn chars(&self) -> impl Iterator<Item = char> + '_ {
        let single = if self.3 & REFERENCE == 0 && self.3 != 0 {
            char::from_u32(self.3)
        } else {
            None
        };
        std::iter::once(self.char())
            .chain(single)
            .chain(self.cluster().unwrap_or_default())
    }

    /// Adds a combining mark. Two or more marks live in `overflow`, the store
    /// of this cell's terminal.
    pub(crate) fn combine(&mut self, ch: char, overflow: &mut Overflow) -> Combined {
        if self.is_empty() {
            // Nothing to join: the mark becomes the glyph.
            self.0 = ch;
            return Combined::Kept;
        }
        if self.3 == 0 {
            self.3 = u32::from(ch);
            return Combined::Kept;
        }
        let Some((slot, store)) = overflow.claim() else {
            return Combined::Dropped;
        };
        let mut store = locked(&store);
        let parent = match referenced(self.3) {
            // A reference from another terminal's store cannot be extended.
            Some((from, id)) if from == slot => id,
            Some(_) => return Combined::Dropped,
            None => {
                let Some(first) = char::from_u32(self.3) else {
                    return Combined::Dropped;
                };
                match store.intern(None, first) {
                    Some(id) => id,
                    None => return Combined::StoreFull,
                }
            }
        };
        if store.depth(parent) >= MAX_COMBINING_MARKS {
            return Combined::Dropped;
        }
        match store.intern(Some(parent), ch) {
            Some(id) => {
                self.3 = reference(slot, id);
                Combined::Kept
            }
            None => Combined::StoreFull,
        }
    }

    pub(crate) fn occupancy(&self) -> Occupancy {
        self.1
    }

    pub fn width(&self) -> u8 {
        self.1.width()
    }

    pub fn pen(&self) -> &Pen {
        &self.2
    }

    pub(crate) fn set(&mut self, ch: char, occupancy: Occupancy, pen: Pen) {
        *self = Self::new(ch, occupancy, pen);
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank(Pen::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(count: usize) -> Vec<char> {
        (0..count)
            .map(|i| char::from_u32(0x300 + u32::try_from(i % 16).unwrap()).unwrap())
            .collect()
    }

    fn clustered(marks: &[char], overflow: &mut Overflow) -> Cell {
        let mut cell = Cell::new('x', Occupancy::Single, Pen::default());
        for &mark in marks {
            assert_eq!(cell.combine(mark, overflow), Combined::Kept);
        }
        cell
    }

    /// `count` clusters of two marks that share no node.
    fn distinct(count: u32) -> impl Iterator<Item = [char; 2]> {
        // `combine` stores any scalar it is given.
        (0..count).map(|i| {
            [
                char::from_u32(0x4E00 + i).unwrap(),
                char::from_u32(0x300).unwrap(),
            ]
        })
    }

    #[test]
    fn a_cell_is_small() {
        assert!(size_of::<Cell>() <= 20, "{}", size_of::<Cell>());
    }

    #[test]
    fn references_and_single_marks_are_told_apart() {
        for slot in [0, 1, CLUSTER_SLOTS - 1] {
            for id in [0, 1, MAX_CLUSTER_NODES - 1] {
                let id = u16::try_from(id).unwrap();
                let reference = reference(slot, id);
                assert_eq!(char::from_u32(reference), None);
                assert_eq!(referenced(reference), Some((slot, id)));
            }
        }
        assert_eq!(referenced(u32::from('\u{301}')), None);
        assert_eq!(referenced(u32::from(char::MAX)), None);
        assert_eq!(referenced(0), None);
    }

    #[test]
    fn a_cell_keeps_every_mark_up_to_the_limit_and_equal_clusters_compare_equal() {
        let marks = marks(MAX_COMBINING_MARKS);
        let (mut one, mut other) = (Overflow::default(), Overflow::default());
        let mut first = clustered(&marks, &mut one);
        let same = clustered(&marks, &mut one);
        let elsewhere = clustered(&marks, &mut other);
        assert_eq!(first, same);
        // Another terminal's store names the cluster with another reference.
        assert_ne!(first.3, elsewhere.3);
        assert_eq!(first, elsewhere);
        let hash = |cell: &Cell| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            cell.hash(&mut hasher);
            hasher.finish()
        };
        assert_eq!(hash(&first), hash(&elsewhere));
        let expected: Vec<char> = std::iter::once('x').chain(marks.iter().copied()).collect();
        assert_eq!(first.chars().collect::<Vec<_>>(), expected);
        assert_eq!(first.combine('\u{301}', &mut one), Combined::Dropped);
        assert_eq!(first.chars().collect::<Vec<_>>(), expected);
        // One mark stays in the cell.
        let mut fresh = Overflow::default();
        let single = clustered(&marks[..1], &mut fresh);
        assert!(fresh.claimed.is_none());
        assert_eq!(single.chars().collect::<Vec<_>>(), ['x', marks[0]]);
    }

    #[test]
    fn a_full_store_sweeps_what_no_cell_names_and_leaves_other_terminals_alone() {
        let mut busy = Overflow::default();
        let half = u32::try_from(MAX_CLUSTER_NODES / 2).unwrap();
        let cells: Vec<Cell> = distinct(half)
            .map(|marks| clustered(&marks, &mut busy))
            .collect();
        let mut next = Cell::new('y', Occupancy::Single, Pen::default());
        assert_eq!(next.combine('\u{302}', &mut busy), Combined::Kept);
        assert_eq!(next.combine('\u{303}', &mut busy), Combined::StoreFull);

        let mut other = Overflow::default();
        assert_eq!(clustered(&marks(9), &mut other).chars().count(), 10);

        // Every node is named: nothing to gain.
        assert!(!busy.sweep(cells.iter()));
        assert_eq!(next.combine('\u{303}', &mut busy), Combined::StoreFull);

        let kept = &cells[..100];
        assert!(busy.sweep(kept.iter()));
        assert_eq!(next.combine('\u{303}', &mut busy), Combined::Kept);
        assert_eq!(
            next.chars().collect::<Vec<_>>(),
            ['y', '\u{302}', '\u{303}']
        );
        for (cell, marks) in kept.iter().zip(distinct(100)) {
            assert_eq!(cell.chars().skip(1).collect::<Vec<_>>(), marks);
            assert_eq!(*cell, clustered(&marks, &mut busy), "kept nodes are shared");
        }
    }

    #[test]
    fn a_dropped_terminal_frees_its_slot() {
        let mut first = Overflow::default();
        clustered(&marks(2), &mut first);
        let slot = first.claimed.as_ref().unwrap().0;
        let store = Arc::downgrade(&first.claimed.as_ref().unwrap().1);
        assert!(slots().stores[slot].is_some());
        drop(first);
        assert!(store.upgrade().is_none(), "the nodes are freed");
    }
}
