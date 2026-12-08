// Serial HighsNodeQueue policies from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::compensated::Compensated;
use super::{BoundChange, BoundSide};
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeSet, BinaryHeap};
use std::ops::Bound::{Excluded, Unbounded};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Key(f64);

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.partial_cmp(&other.0).expect("ordered queue key")
    }
}

#[derive(Clone, Debug)]
pub struct OpenMipNode {
    pub changes: Vec<BoundChange>,
    pub branch_positions: Vec<usize>,
    pub lower_bound: f64,
    pub estimate: f64,
    pub depth: u32,
}

type LowerKey = (Key, usize, Key, usize);
type EstimateKey = (Key, Reverse<usize>, usize);
type ColumnIndex = BTreeSet<(Key, usize)>;

#[derive(Debug)]
pub struct SerialNodeQueue {
    nodes: Vec<Option<OpenMipNode>>,
    free: BinaryHeap<Reverse<usize>>,
    lower: BTreeSet<LowerKey>,
    estimate: BTreeSet<EstimateKey>,
    suboptimal: BTreeSet<(Key, usize)>,
    columns: Vec<[ColumnIndex; 2]>,
    optimality_limit: f64,
}

impl SerialNodeQueue {
    pub fn new(columns: usize) -> Self {
        Self {
            nodes: Vec::new(),
            free: BinaryHeap::new(),
            lower: BTreeSet::new(),
            estimate: BTreeSet::new(),
            suboptimal: BTreeSet::new(),
            columns: vec![[BTreeSet::new(), BTreeSet::new()]; columns],
            optimality_limit: f64::INFINITY,
        }
    }

    pub fn set_optimality_limit(&mut self, limit: f64) {
        self.optimality_limit = limit;
    }

    pub fn len(&self) -> usize {
        self.lower.len() + self.suboptimal.len()
    }

    pub fn active_len(&self) -> usize {
        self.lower.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lower.is_empty()
    }

    pub fn best_lower_bound(&self) -> f64 {
        let best = self.lower.first().map_or(f64::INFINITY, |key| key.0.0);
        self.suboptimal.first().map_or(best, |key| {
            let suboptimal = key.0.0;
            if best < suboptimal { best } else { suboptimal }
        })
    }

    pub fn best_bound_change_count(&self) -> Option<usize> {
        self.lower
            .first()
            .map(|key| key.1)
            .into_iter()
            .chain(
                self.suboptimal
                    .first()
                    .map(|key| self.node(key.1).changes.len()),
            )
            .min()
    }

    pub fn branch_counts(&self, column: usize) -> [usize; 2] {
        self.columns[column].each_ref().map(BTreeSet::len)
    }

    pub fn branch_counts_at(&self, column: usize, value: f64) -> [usize; 2] {
        let [lower, upper] = &self.columns[column];
        [
            lower
                .range((Excluded((Key(value), usize::MAX)), Unbounded))
                .count(),
            upper.range(..(Key(value), 0)).count(),
        ]
    }

    pub fn insert(&mut self, mut node: OpenMipNode) -> (usize, f64) {
        assert!(!node.lower_bound.is_nan() && node.estimate < f64::INFINITY);
        let suboptimal = node.lower_bound > self.optimality_limit;
        let mut mass = 0.;
        if suboptimal {
            mass = weight(node.depth);
            node.estimate = f64::INFINITY;
        }
        let slot = self
            .free
            .pop()
            .map_or(self.nodes.len(), |Reverse(slot)| slot);
        if suboptimal {
            self.suboptimal.insert((Key(node.lower_bound), slot));
        } else {
            self.lower.insert(lower_key(slot, &node));
            self.estimate.insert(estimate_key(slot, &node));
        }
        for change in &node.changes {
            self.columns[change.column][side_slot(change.side)].insert((Key(change.value), slot));
        }
        if slot == self.nodes.len() {
            self.nodes.push(Some(node));
        } else {
            self.nodes[slot] = Some(node);
        }
        (slot, mass)
    }

    pub fn pop_best_bound(&mut self) -> Option<OpenMipNode> {
        let slot = self.lower.first()?.3;
        Some(self.remove(slot))
    }

    pub fn pop_best_estimate(&mut self) -> Option<OpenMipNode> {
        let slot = self.estimate.first()?.2;
        Some(self.remove(slot))
    }

    pub fn perform_bounding(&mut self, cutoff: f64) -> f64 {
        if self.lower.is_empty() {
            return 0.;
        }
        let mut mass = Compensated::new(0.);
        while let Some(&(lower, _, _, slot)) = self.lower.last() {
            if lower.0 < cutoff {
                break;
            }
            mass.add(weight(self.remove(slot).depth));
        }
        if self.optimality_limit < cutoff {
            while let Some(&key) = self.lower.last() {
                let (lower, _, _, slot) = key;
                if lower.0 < self.optimality_limit {
                    break;
                }
                let node = self.nodes[slot].as_mut().expect("queued node");
                self.estimate.remove(&estimate_key(slot, node));
                self.lower.remove(&key);
                mass.add(weight(node.depth));
                node.estimate = f64::INFINITY;
                self.suboptimal.insert((lower, slot));
            }
        }
        while let Some(&(lower, slot)) = self.suboptimal.last() {
            if lower.0 < cutoff {
                break;
            }
            self.remove(slot);
        }
        mass.value()
    }

    pub fn check_global_bounds(&mut self, column: usize, lb: f64, ub: f64, tolerance: f64) -> f64 {
        let [lower, upper] = &self.columns[column];
        let ids: BTreeSet<_> = lower
            .range((Key(ub + tolerance), 0)..)
            .chain(upper.range(..=(Key(lb - tolerance), usize::MAX)))
            .map(|&(_, slot)| slot)
            .collect();
        let mut mass = Compensated::new(0.);
        for slot in ids {
            let node = self.remove(slot);
            if node.estimate != f64::INFINITY {
                mass.add(weight(node.depth));
            }
        }
        mass.value()
    }

    fn node(&self, slot: usize) -> &OpenMipNode {
        self.nodes[slot].as_ref().expect("queued node")
    }

    fn remove(&mut self, slot: usize) -> OpenMipNode {
        let node = self.nodes[slot].take().expect("queued node");
        if node.estimate == f64::INFINITY {
            self.suboptimal.remove(&(Key(node.lower_bound), slot));
        } else {
            self.lower.remove(&lower_key(slot, &node));
            self.estimate.remove(&estimate_key(slot, &node));
        }
        for change in &node.changes {
            self.columns[change.column][side_slot(change.side)].remove(&(Key(change.value), slot));
        }
        self.free.push(Reverse(slot));
        node
    }
}

fn side_slot(side: BoundSide) -> usize {
    usize::from(side == BoundSide::Upper)
}

fn weight(depth: u32) -> f64 {
    // The exponent field also represents the normal powers of two exactly.
    // Multiplying a normalized fraction handles the small subnormal powers.
    if depth <= 1023 {
        f64::from_bits((1024 - u64::from(depth)) << 52)
    } else if depth <= 1075 {
        f64::from_bits(1 << (1075 - depth))
    } else {
        0.
    }
}

fn lower_key(slot: usize, node: &OpenMipNode) -> LowerKey {
    (
        Key(node.lower_bound),
        node.changes.len(),
        Key(node.estimate),
        slot,
    )
}

fn estimate_key(slot: usize, node: &OpenMipNode) -> EstimateKey {
    (
        Key(0.5 * node.lower_bound + 0.5 * node.estimate),
        Reverse(node.changes.len()),
        slot,
    )
}
