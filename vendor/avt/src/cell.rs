use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use crate::pen::Pen;

/// Combining scalars stored in the cell itself.
const INLINE_MARKS: usize = 8;

/// The most combining scalars one cell keeps, inline and in overflow
/// together. A further mark is dropped and the checkpoint is declined.
pub const MAX_COMBINING_MARKS: usize = 32;

/// Terminals that can hold overflow marks at the same time. Each claims a
/// slot on its first overflow mark and frees it when it is dropped or reset.
const OVERFLOW_SLOTS: usize = 64;

/// Overflow nodes one terminal may hold. Each node holds one mark and its
/// predecessor, so a cluster that grows by one mark adds one node and equal
/// clusters of the same terminal share their nodes. A terminal that fills
/// its own store declines its checkpoint; other terminals are unaffected.
const MAX_OVERFLOW_NODES: usize = 2048;

/// A full cell's last slot refers to a node of its terminal's store with a
/// scalar from plane 15 or 16: the slot in the high bits, the node in the
/// low eleven. Private use scalars have width 1, so `is_combining` never
/// accepts one and no printed mark is mistaken for a reference.
const OVERFLOW_BASE: u32 = 0xF_0000;
const NODE_BITS: u32 = 11;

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
}

impl Store {
    /// The node for `mark` after `parent`, added if there is room.
    fn intern(&mut self, parent: Option<u16>, mark: char) -> Option<u16> {
        if let Some(&id) = self.index.get(&(parent, mark)) {
            return Some(id);
        }
        if self.nodes.len() >= MAX_OVERFLOW_NODES {
            return None;
        }
        let depth = parent.map_or(1, |parent| self.nodes[usize::from(parent)].depth + 1);
        let id = u16::try_from(self.nodes.len()).ok()?;
        self.nodes.push(Node {
            parent,
            mark,
            depth,
        });
        self.index.insert((parent, mark), id);
        Some(id)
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
struct Slots {
    stores: Vec<Option<Arc<Mutex<Store>>>>,
    /// Where the next claim starts looking, so a freed slot is reused last.
    next: usize,
}

fn slots() -> MutexGuard<'static, Slots> {
    static SLOTS: OnceLock<Mutex<Slots>> = OnceLock::new();
    SLOTS
        .get_or_init(|| {
            Mutex::new(Slots {
                stores: vec![None; OVERFLOW_SLOTS],
                next: 0,
            })
        })
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn locked(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One terminal's overflow marks. It claims a slot on the first mark that
/// needs one; dropping it, as a reset or the end of the terminal does, frees
/// the slot and every node. Cells must not be read after their terminal is
/// gone: a reference into a freed slot shows only the inline marks, or the
/// marks of the terminal that claimed the slot since.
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
            let mut table = slots();
            let start = table.next;
            let free = (0..OVERFLOW_SLOTS)
                .map(|offset| (start + offset) % OVERFLOW_SLOTS)
                .find(|&slot| table.stores[slot].is_none())?;
            let store = Arc::new(Mutex::new(Store::default()));
            table.stores[free] = Some(Arc::clone(&store));
            table.next = (free + 1) % OVERFLOW_SLOTS;
            self.claimed = Some((free, store));
        }
        self.claimed
            .as_ref()
            .map(|(slot, store)| (*slot, Arc::clone(store)))
    }
}

impl Drop for Overflow {
    fn drop(&mut self) {
        if let Some((slot, _)) = self.claimed.take() {
            slots().stores[slot] = None;
        }
    }
}

fn reference(slot: usize, id: u16) -> char {
    let slot = u32::try_from(slot).expect("a slot index fits in u32");
    char::from_u32(OVERFLOW_BASE + (slot << NODE_BITS) + u32::from(id))
        .expect("planes 15 and 16 hold every slot and node")
}

/// The slot and node a reference names.
fn referenced(slot: char) -> Option<(usize, u16)> {
    let code = u32::from(slot).checked_sub(OVERFLOW_BASE)?;
    let node = u16::try_from(code & ((1 << NODE_BITS) - 1)).ok()?;
    let slot = usize::try_from(code >> NODE_BITS).ok()?;
    (slot < OVERFLOW_SLOTS && usize::from(node) < MAX_OVERFLOW_NODES).then_some((slot, node))
}

/// The overflow marks a reference names, in printed order.
fn overflow_marks(slot: usize, id: u16) -> Vec<char> {
    let store = slots().stores[slot].clone();
    store.map_or_else(Vec::new, |store| locked(&store).marks(id))
}

#[derive(Debug, Copy, Clone)]
pub struct Cell(char, Occupancy, Pen, [char; INLINE_MARKS]);

impl Cell {
    /// The marks after the base, inline and overflow, when the cell holds a
    /// reference; `None` for a cell whose marks all fit inline.
    fn overflowed(&self) -> Option<Vec<char>> {
        let (slot, id) = referenced(self.3[INLINE_MARKS - 1])?;
        let mut marks = self.3[..INLINE_MARKS - 1].to_vec();
        marks.extend(overflow_marks(slot, id));
        Some(marks)
    }
}

/// Cells of different terminals refer to different stores, so a cell with
/// overflow marks compares and hashes by the marks it names.
impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        if (self.0, self.1, self.2) != (other.0, other.1, other.2) {
            return false;
        }
        if self.3 == other.3 {
            return true;
        }
        match (self.overflowed(), other.overflowed()) {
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
        match self.overflowed() {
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
        Cell(ch, occupancy, pen, ['\0'; INLINE_MARKS])
    }

    pub(crate) fn blank(pen: Pen) -> Self {
        Self::new('\0', Occupancy::Single, pen)
    }

    pub(crate) fn is_default(&self) -> bool {
        self.0 == '\0' && self.3[0] == '\0' && self.1 == Occupancy::Single && self.2.is_default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0 == '\0' && self.3[0] == '\0'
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
        // A reference in the last slot stands for that slot's mark and every
        // mark printed after it.
        let (inline, overflow) = match referenced(self.3[INLINE_MARKS - 1]) {
            Some((slot, id)) => (INLINE_MARKS - 1, overflow_marks(slot, id)),
            None => (INLINE_MARKS, Vec::new()),
        };
        std::iter::once(self.char())
            .chain(
                self.3
                    .iter()
                    .copied()
                    .take(inline)
                    .take_while(|&ch| ch != '\0'),
            )
            .chain(overflow)
    }

    /// Adds a combining mark, keeping marks past the inline slots in
    /// `overflow`, the store of this cell's terminal. Returns false when the
    /// cluster already holds `MAX_COMBINING_MARKS`, the store is full, or no
    /// slot is free; the mark is dropped.
    pub(crate) fn combine(&mut self, ch: char, overflow: &mut Overflow) -> bool {
        if let Some(slot) = self.3.iter_mut().find(|slot| **slot == '\0') {
            *slot = ch;
            return true;
        }
        let last = self.3[INLINE_MARKS - 1];
        let Some((slot, store)) = overflow.claim() else {
            return false;
        };
        let mut store = locked(&store);
        let parent = match referenced(last) {
            // A reference from another terminal's store cannot be extended.
            Some((from, id)) if from == slot => id,
            Some(_) => return false,
            None => match store.intern(None, last) {
                Some(id) => id,
                None => return false,
            },
        };
        if INLINE_MARKS - 1 + store.depth(parent) >= MAX_COMBINING_MARKS {
            return false;
        }
        match store.intern(Some(parent), ch) {
            Some(id) => {
                self.3[INLINE_MARKS - 1] = reference(slot, id);
                true
            }
            None => false,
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

    #[test]
    fn overflow_references_are_never_combining_marks() {
        for slot in [0, 1, OVERFLOW_SLOTS - 1] {
            for id in [0, 1, MAX_OVERFLOW_NODES - 1] {
                let id = u16::try_from(id).unwrap();
                let reference = reference(slot, id);
                assert!(!crate::is_combining(reference), "{reference:?}");
                assert_eq!(referenced(reference), Some((slot, id)));
            }
        }
        assert_eq!(referenced('\u{301}'), None);
        assert_eq!(referenced('\0'), None);
    }

    #[test]
    fn a_cell_keeps_every_mark_up_to_the_limit_and_equal_clusters_compare_equal() {
        let marks = marks(MAX_COMBINING_MARKS);
        let (mut one, mut other) = (Overflow::default(), Overflow::default());
        let mut first = Cell::new('x', Occupancy::Single, Pen::default());
        let mut same = first;
        let mut elsewhere = first;
        for &mark in &marks {
            assert!(first.combine(mark, &mut one));
            assert!(same.combine(mark, &mut one));
            assert!(elsewhere.combine(mark, &mut other));
        }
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
        assert!(!first.combine('\u{301}', &mut one));
        assert_eq!(first.chars().collect::<Vec<_>>(), expected);
        // Eight marks still fit inline, without a reference.
        let mut inline = Cell::new('y', Occupancy::Single, Pen::default());
        for &mark in &marks[..INLINE_MARKS] {
            assert!(inline.combine(mark, &mut one));
        }
        assert_eq!(referenced(inline.3[INLINE_MARKS - 1]), None);
        assert_eq!(inline.chars().count(), 1 + INLINE_MARKS);
    }

    #[test]
    fn one_terminal_filling_its_store_leaves_others_theirs_and_frees_it_when_dropped() {
        let mut busy = Overflow::default();
        // Distinct eighth and ninth marks: each cluster needs two new nodes.
        let mut filled = false;
        'fill: for eighth in 0x300..0x370 {
            for ninth in 0x1DC0..0x1E00 {
                let mut cell = Cell::new('x', Occupancy::Single, Pen::default());
                for &mark in &marks(INLINE_MARKS - 1) {
                    assert!(cell.combine(mark, &mut busy));
                }
                let eighth = char::from_u32(eighth).unwrap();
                let ninth = char::from_u32(ninth).unwrap();
                if !(cell.combine(eighth, &mut busy) && cell.combine(ninth, &mut busy)) {
                    filled = true;
                    break 'fill;
                }
            }
        }
        assert!(filled, "the busy terminal fills its own store");
        let slot = busy.claimed.as_ref().unwrap().0;

        let nine = |overflow: &mut Overflow| {
            let mut cell = Cell::new('z', Occupancy::Single, Pen::default());
            let added = marks(INLINE_MARKS)
                .into_iter()
                .chain(['\u{20D0}'])
                .all(|mark| cell.combine(mark, overflow));
            (added, cell)
        };
        let mut fresh = Overflow::default();
        let (added, cell) = nine(&mut fresh);
        assert!(added, "a second terminal keeps its own nine-mark cluster");
        assert_eq!(cell.chars().count(), 1 + INLINE_MARKS + 1);

        drop(busy);
        assert!(slots().stores[slot].is_none(), "the slot is freed");
        let mut later = Overflow::default();
        let (added, cell) = nine(&mut later);
        assert!(added);
        assert_eq!(cell.chars().last(), Some('\u{20D0}'));
    }
}
