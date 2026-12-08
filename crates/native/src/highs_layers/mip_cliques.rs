//! Two-literal clique slots used by serial presolve probing. See LICENSE-HiGHS.
use super::highs_hash::tie_hash;
use std::collections::HashMap;

pub(super) type Literal = (usize, bool);
pub(super) type CliqueEdge = [Literal; 2];

#[derive(Clone, Debug, Default)]
pub(super) struct ProbeCliques {
    slots: Vec<Option<CliqueEdge>>,
    free: Vec<usize>,
    memberships: Vec<[Vec<usize>; 2]>,
    pairs: HashMap<CliqueEdge, Vec<usize>>,
}

impl ProbeCliques {
    pub(super) fn new(columns: usize) -> Self {
        Self {
            memberships: vec![Default::default(); columns],
            ..Self::default()
        }
    }

    pub(super) fn enabled(&self) -> bool {
        !self.memberships.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.slots.len() - self.free.len()
    }

    pub(super) fn edges(&self) -> impl Iterator<Item = CliqueEdge> + '_ {
        self.slots.iter().filter_map(|edge| *edge)
    }

    fn entries(&self, (column, value): Literal) -> &[usize] {
        &self.memberships[column][usize::from(value)]
    }

    fn insert_membership(&mut self, (column, value): Literal, slot: usize) {
        let entries = &mut self.memberships[column][usize::from(value)];
        let hash = tie_hash(0, slot) >> 48;
        let position = entries.partition_point(|&existing| tie_hash(0, existing) >> 48 > hash);
        entries.insert(position, slot);
    }

    pub(super) fn insert(&mut self, edge: CliqueEdge) {
        let slot = if let Some(slot) = self.free.pop() {
            self.slots[slot] = Some(edge);
            slot
        } else {
            self.slots.push(Some(edge));
            self.slots.len() - 1
        };
        for literal in edge {
            self.insert_membership(literal, slot);
        }
        self.link_pair(edge, slot);
    }

    fn key(mut edge: CliqueEdge) -> CliqueEdge {
        if edge[0] > edge[1] {
            edge.swap(0, 1);
        }
        edge
    }

    fn link_pair(&mut self, edge: CliqueEdge, slot: usize) {
        // HighsCliqueTable retains the first clique for an edge and links
        // subsequent copies immediately after that first slot.
        let chain = self.pairs.entry(Self::key(edge)).or_default();
        chain.insert(usize::from(!chain.is_empty()), slot);
    }

    fn unlink_pair(&mut self, edge: CliqueEdge, slot: usize) {
        let key = Self::key(edge);
        let chain = self.pairs.get_mut(&key).expect("linked pair");
        chain.retain(|&candidate| candidate != slot);
        if chain.is_empty() {
            self.pairs.remove(&key);
        }
    }

    pub(super) fn contains(&self, a: Literal, b: Literal) -> bool {
        self.pairs.contains_key(&Self::key([a, b]))
    }

    fn partner(&self, a: Literal, slot: usize) -> Literal {
        let [x, y] = self.slots[slot].expect("active clique");
        if a == x { y } else { x }
    }

    pub(super) fn implications(&self, a: Literal) -> impl DoubleEndedIterator<Item = Literal> + '_ {
        self.entries(a)
            .iter()
            .map(move |&slot| self.partner(a, slot))
    }

    fn remove(&mut self, slot: usize) {
        let Some(pair) = self.slots[slot].take() else {
            return;
        };
        for (column, value) in pair {
            self.memberships[column][usize::from(value)].retain(|&candidate| candidate != slot);
        }
        self.unlink_pair(pair, slot);
        self.free.push(slot);
    }

    pub(super) fn remove_edge(&mut self, a: Literal, b: Literal) -> usize {
        let key = Self::key([a, b]);
        let mut removed = 0;
        while let Some(chain) = self.pairs.get(&key) {
            self.remove(chain[0]);
            removed += 1;
        }
        removed
    }

    pub(super) fn remove_literal(&mut self, a: Literal) {
        while let Some(&slot) = self.entries(a).first() {
            self.remove(slot);
        }
    }

    pub(super) fn replace_column(&mut self, column: usize, related: usize, invert: bool) {
        for side in [true, false] {
            let from = (column, side);
            let to = (related, side ^ invert);
            let entries = std::mem::take(&mut self.memberships[column][usize::from(side)]);
            for slot in entries {
                let partner = self.partner(from, slot);
                if to.0 == partner.0 {
                    self.remove(slot);
                    continue;
                }
                let mut pair = self.slots[slot].expect("active clique");
                self.unlink_pair(pair, slot);
                let position = usize::from(pair[0] != from);
                pair[position] = to;
                self.slots[slot] = Some(pair);
                self.link_pair(pair, slot);
                self.insert_membership(to, slot);
            }
        }
    }
}

pub(super) fn complement((column, value): Literal) -> Literal {
    (column, !value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substituted_duplicate_edges_recycle_slots_in_pair_chain_order() {
        let mut cliques = ProbeCliques::new(4);
        let edge = [(0, false), (1, true)];
        cliques.insert(edge);
        cliques.insert([(0, false), (2, true)]);
        cliques.insert([(0, false), (3, true)]);
        cliques.replace_column(2, 1, false);
        cliques.replace_column(3, 1, false);

        assert_eq!(cliques.remove_edge(edge[0], edge[1]), 3);
        assert_eq!(cliques.free, [0, 2, 1]);
        assert!(!cliques.contains(edge[0], edge[1]));

        cliques.insert(edge);
        assert_eq!(cliques.slots[1], Some(edge));
    }
}
