//! Open branch-and-bound nodes and the node-selection rules.
//!
//! `best_bound` (the default) always takes the node with the smallest bound,
//! deeper first and then newer first on ties, exactly as the former binary
//! heap did. `hybrid` follows HiGHS (`HighsNodeQueue`, `HighsMipSolver.cpp`
//! `prepareNodes`): it takes the node with the smallest
//! `0.5 · bound + 0.5 · estimate`, and every tenth selection the best-bound
//! node, so the global bound keeps moving. Plunging (`pop_newest`) takes the
//! most recently queued node that was created after a given serial, which is
//! the open sibling nearest to the end of the current dive.
//!
//! Selection never changes what is proved: the frontier bound is always the
//! smallest bound over all open nodes, read from the bound heap, whichever
//! rule chose the next node.
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};

/// Every this many queue selections, `hybrid` takes the best-bound node.
const BEST_BOUND_EVERY: u64 = 10;

#[derive(Clone, Copy)]
struct Entry {
    key: f64,
    depth: usize,
    serial: u64,
}
impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Entry {
    /// The maximum is selected first: smaller key, then deeper, then newer.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .key
            .total_cmp(&self.key)
            .then(self.depth.cmp(&other.depth))
            .then(self.serial.cmp(&other.serial))
    }
}

pub(crate) struct Frontier<T> {
    nodes: BTreeMap<u64, T>,
    bound: BinaryHeap<Entry>,
    hybrid: Option<BinaryHeap<Entry>>,
    selections: u64,
    last_best_bound: u64,
    /// Selections by rule: best bound, hybrid key, plunge.
    pub counts: [u64; 3],
}

impl<T> Frontier<T> {
    pub fn new(hybrid: bool) -> Self {
        Self {
            nodes: BTreeMap::new(),
            bound: BinaryHeap::new(),
            hybrid: hybrid.then(BinaryHeap::new),
            selections: 0,
            last_best_bound: 0,
            counts: [0; 3],
        }
    }

    /// Queues `node` with bound `key` (`-inf` when unknown) and the estimate
    /// used by `hybrid` (the bound when there is none).
    pub fn push(&mut self, key: f64, depth: usize, estimate: Option<f64>, serial: u64, node: T) {
        self.bound.push(Entry { key, depth, serial });
        if let Some(h) = &mut self.hybrid {
            let estimate = estimate.filter(|e| e.is_finite()).unwrap_or(key);
            let blended = if key.is_finite() {
                0.5 * key + 0.5 * estimate.max(key)
            } else {
                key
            };
            h.push(Entry {
                key: blended,
                depth,
                serial,
            });
        }
        self.nodes.insert(serial, node);
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// The node with the smallest bound.
    pub fn peek_bound(&self) -> Option<&T> {
        self.bound.peek().map(|e| &self.nodes[&e.serial])
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.nodes.values_mut()
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.nodes.values()
    }

    fn take(&mut self, serial: u64) -> Option<T> {
        let q = self.nodes.remove(&serial);
        self.clean();
        q
    }

    /// Drops heap tops whose nodes were taken by another rule, so that
    /// `peek_bound` is exact.
    fn clean(&mut self) {
        while self
            .bound
            .peek()
            .is_some_and(|e| !self.nodes.contains_key(&e.serial))
        {
            self.bound.pop();
        }
        if let Some(h) = &mut self.hybrid {
            while h
                .peek()
                .is_some_and(|e| !self.nodes.contains_key(&e.serial))
            {
                h.pop();
            }
        }
    }

    /// The next node from the queue by the configured rule.
    pub fn pop(&mut self) -> Option<T> {
        self.selections += 1;
        let hybrid_turn =
            self.hybrid.is_some() && self.selections - self.last_best_bound < BEST_BOUND_EVERY;
        let serial = if hybrid_turn {
            let e = self.hybrid.as_mut()?.pop()?;
            self.counts[1] += 1;
            e.serial
        } else {
            let e = self.bound.pop()?;
            self.last_best_bound = self.selections;
            self.counts[0] += 1;
            e.serial
        };
        self.take(serial)
    }

    /// The newest node created after serial `floor`, if any.
    pub fn pop_newest(&mut self, floor: u64) -> Option<T> {
        let (&serial, _) = self.nodes.range(floor + 1..).next_back()?;
        self.counts[2] += 1;
        self.take(serial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_bound_order_matches_the_former_heap() {
        let mut f = Frontier::new(false);
        for (serial, (key, depth)) in [(3., 1), (1., 2), (1., 5), (2., 9), (1., 5)]
            .into_iter()
            .enumerate()
        {
            f.push(key, depth, None, serial as u64, serial);
        }
        let order: Vec<_> = std::iter::from_fn(|| f.pop()).collect();
        // Smallest key, then deeper, then newer.
        assert_eq!(order, vec![4, 2, 1, 3, 0]);
    }

    #[test]
    fn hybrid_alternates_with_best_bound_and_keeps_the_bound_exact() {
        let mut f = Frontier::new(true);
        // Node 0 has the best bound but a poor estimate.
        f.push(0., 1, Some(100.), 0, "bound");
        for s in 1..12 {
            f.push(1., 1, Some(1.), s, "estimate");
        }
        for _ in 0..9 {
            assert_eq!(f.pop().unwrap(), "estimate");
            // The global bound still comes from the best-bound node.
            assert_eq!(*f.peek_bound().unwrap(), "bound");
        }
        // Every tenth selection is the best-bound node.
        assert_eq!(f.pop().unwrap(), "bound");
        assert_eq!(*f.peek_bound().unwrap(), "estimate");
        assert_eq!(f.counts, [1, 9, 0]);
    }

    #[test]
    fn plunge_takes_the_newest_node_above_the_floor() {
        let mut f = Frontier::new(false);
        for s in 0..5 {
            f.push(s as f64, 1, None, s, s);
        }
        assert_eq!(f.pop_newest(2).unwrap(), 4);
        assert_eq!(f.pop_newest(2).unwrap(), 3);
        assert!(f.pop_newest(2).is_none());
        assert_eq!(*f.peek_bound().unwrap(), 0);
        assert_eq!(f.len(), 3);
    }
}
