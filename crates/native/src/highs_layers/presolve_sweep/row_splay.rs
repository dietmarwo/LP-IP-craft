use std::cmp::Ordering;
use std::collections::BTreeMap;

use super::SparseMatrix;

#[derive(Clone, Debug, Default)]
struct Row {
    root: Option<usize>,
    links: BTreeMap<usize, [Option<usize>; 2]>,
}

impl Row {
    fn link(&mut self, root: usize, side: usize, child: Option<usize>) {
        self.links.get_mut(&root).expect("live key")[side] = child;
    }

    fn splay(&mut self, key: usize) {
        let Some(mut root) = self.root else {
            return;
        };
        let mut partition = [Vec::new(), Vec::new()];
        loop {
            let side = match key.cmp(&root) {
                Ordering::Less => 0,
                Ordering::Greater => 1,
                Ordering::Equal => break,
            };
            let Some(mut next) = self.links[&root][side] else {
                break;
            };
            let descend = if side == 0 { key < next } else { key > next };
            if descend {
                let inner = self.links[&next][1 - side];
                self.link(root, side, inner);
                self.link(next, 1 - side, Some(root));
                root = next;
                let Some(child) = self.links[&root][side] else {
                    break;
                };
                next = child;
            }
            partition[1 - side].push(root);
            root = next;
        }
        for (side, branch) in partition.into_iter().enumerate() {
            let mut child = self.links[&root][side];
            for node in branch.into_iter().rev() {
                self.link(node, 1 - side, child);
                child = Some(node);
            }
            self.link(root, side, child);
        }
        self.root = Some(root);
    }

    fn insert(&mut self, key: usize) {
        self.splay(key);
        let mut links = [None, None];
        if let Some(root) = self.root {
            debug_assert_ne!(root, key);
            let side = usize::from(key > root);
            links[side] = self.links[&root][side];
            links[1 - side] = Some(root);
            self.link(root, side, None);
        }
        self.links.insert(key, links);
        self.root = Some(key);
    }

    fn remove(&mut self, key: usize) {
        self.splay(key);
        if self.root != Some(key) {
            return;
        }
        let [left, right] = self.links.remove(&key).expect("live key");
        self.root = left;
        self.splay(key);
        if let Some(root) = self.root {
            self.link(root, 1, right);
        } else {
            self.root = right;
        }
    }

    fn preorder(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.links.len());
        let mut pending = Vec::from_iter(self.root);
        while let Some(node) = pending.pop() {
            order.push(node);
            pending.extend(self.links[&node].into_iter().rev().flatten());
        }
        order
    }
}

/// Sparse row traversal state keyed by indices from before presolve.
#[derive(Clone, Debug)]
pub(super) struct RowSplay {
    rows: Vec<Row>,
    track_traversal: bool,
}

impl RowSplay {
    pub fn columns(&self, row: usize) -> impl Iterator<Item = usize> + '_ {
        self.rows[row].links.keys().copied()
    }

    pub fn from_csc(matrix: &SparseMatrix, track_traversal: bool) -> Self {
        let mut tree = Self {
            rows: vec![Row::default(); matrix.rows],
            track_traversal,
        };
        for column in 0..matrix.columns {
            for &row in &matrix.index[matrix.start[column]..matrix.start[column + 1]] {
                tree.insert(row, column);
            }
        }
        tree
    }

    pub fn tracks_traversal(&self) -> bool {
        self.track_traversal
    }

    pub fn find(&mut self, row: usize, column: usize) {
        if self.track_traversal {
            self.rows[row].splay(column);
        }
    }

    pub fn insert(&mut self, row: usize, column: usize) {
        if self.track_traversal {
            self.rows[row].insert(column);
        } else {
            self.rows[row].links.insert(column, [None; 2]);
        }
    }

    pub fn remove(&mut self, row: usize, column: usize) {
        if self.track_traversal {
            self.rows[row].remove(column);
        } else {
            self.rows[row].links.remove(&column);
        }
    }

    pub fn clear(&mut self, row: usize) {
        self.rows[row] = Row::default();
    }

    pub fn preorder(&self, row: usize) -> Vec<usize> {
        self.rows[row].preorder()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highs_layers::{HiGhsLp, Orientation};
    use lp_ip_craft::Sense;

    #[test]
    fn coefficient_lookup_changes_preorder_without_changing_support() {
        let mut row = Row::default();
        for key in [17, 18, 27, 739] {
            row.insert(key);
        }
        assert_eq!(row.preorder(), [739, 27, 18, 17]);
        row.splay(18);
        assert_eq!(row.preorder(), [18, 17, 27, 739]);
        row.remove(18);
        assert_eq!(row.preorder(), [17, 27, 739]);
        row.splay(500);
        assert_eq!(row.preorder(), [739, 27, 17]);
    }

    #[test]
    fn sparse_row_removal_preserves_slot_order_and_empty_columns() {
        let matrix = SparseMatrix {
            rows: 4,
            columns: 4,
            orientation: Orientation::Columnwise,
            start: vec![0, 2, 2, 3, 5],
            index: vec![2, 0, 1, 0, 2],
            value: vec![2., 3., 4., -1., 1.],
        };
        let lp = HiGhsLp::new(
            matrix,
            Sense::Minimize,
            0.,
            vec![0.; 4],
            [vec![0.; 4], vec![1.; 4]],
            [vec![0.; 4], vec![1.; 4]],
        );
        for (row, columns) in [(0, &[0, 3][..]), (1, &[2][..]), (3, &[][..])] {
            let (mut expected, mut actual) = (lp.clone(), lp.clone());
            super::super::remove_row(&mut expected, row);
            super::super::remove_sparse_row(&mut actual, row, columns.iter().copied());
            assert_eq!(actual.matrix.start, expected.matrix.start);
            assert_eq!(actual.matrix.index, expected.matrix.index);
            assert_eq!(actual.matrix.value, expected.matrix.value);
            assert_eq!(actual.matrix.rows, expected.matrix.rows);
        }
    }
}
