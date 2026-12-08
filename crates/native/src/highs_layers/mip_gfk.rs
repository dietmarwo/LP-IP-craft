//! Sparse finite-field elimination from HiGHS 1.16.0. See LICENSE-HiGHS.
type Link = Option<usize>;

struct Entry {
    row: usize,
    column: usize,
    value: u32,
    left: Link,
    right: Link,
}

struct Matrix {
    entries: Vec<Entry>,
    row_root: Vec<Link>,
    row_size: Vec<usize>,
    columns: Vec<Vec<usize>>,
    remaining: Vec<usize>,
}

impl Matrix {
    fn splay(&mut self, mut root: usize, target: usize) -> usize {
        let (mut lower_head, mut higher_head): (Link, Link) = (None, None);
        let (mut lower_tail, mut higher_tail): (Link, Link) = (None, None);
        loop {
            let key = self.entries[root].column;
            if target < key {
                let Some(mut left) = self.entries[root].left else {
                    break;
                };
                if target < self.entries[left].column {
                    self.entries[root].left = self.entries[left].right;
                    self.entries[left].right = Some(root);
                    root = left;
                    let Some(next) = self.entries[root].left else {
                        break;
                    };
                    left = next;
                }
                if let Some(tail) = higher_tail {
                    self.entries[tail].left = Some(root);
                } else {
                    higher_head = Some(root);
                }
                higher_tail = Some(root);
                root = left;
            } else if target > key {
                let Some(mut right) = self.entries[root].right else {
                    break;
                };
                if target > self.entries[right].column {
                    self.entries[root].right = self.entries[right].left;
                    self.entries[right].left = Some(root);
                    root = right;
                    let Some(next) = self.entries[root].right else {
                        break;
                    };
                    right = next;
                }
                if let Some(tail) = lower_tail {
                    self.entries[tail].right = Some(root);
                } else {
                    lower_head = Some(root);
                }
                lower_tail = Some(root);
                root = right;
            } else {
                break;
            }
        }
        let (left, right) = (self.entries[root].left, self.entries[root].right);
        if let Some(tail) = lower_tail {
            self.entries[tail].right = left;
        } else {
            lower_head = left;
        }
        if let Some(tail) = higher_tail {
            self.entries[tail].left = right;
        } else {
            higher_head = right;
        }
        self.entries[root].left = lower_head;
        self.entries[root].right = higher_head;
        root
    }

    fn insert(&mut self, row: usize, column: usize, value: u32) {
        let (mut left, mut right) = (None, None);
        if let Some(root) = self.row_root[row] {
            let root = self.splay(root, column);
            if column < self.entries[root].column {
                left = self.entries[root].left.take();
                right = Some(root);
            } else {
                debug_assert_ne!(self.entries[root].column, column);
                right = self.entries[root].right.take();
                left = Some(root);
            }
        }
        let index = self.entries.len();
        self.entries.push(Entry {
            row,
            column,
            value,
            left,
            right,
        });
        self.row_root[row] = Some(index);
        self.row_size[row] += 1;
        self.columns[column].push(index);
        self.remaining[column] += 1;
    }

    fn find(&mut self, row: usize, column: usize) -> Link {
        let root = self.splay(self.row_root[row]?, column);
        self.row_root[row] = Some(root);
        (self.entries[root].column == column).then_some(root)
    }

    fn erase(&mut self, index: usize) {
        let (row, column) = (self.entries[index].row, self.entries[index].column);
        debug_assert_eq!(self.row_root[row], Some(index));
        let right = self.entries[index].right;
        self.row_root[row] = if let Some(left) = self.entries[index].left {
            let root = self.splay(left, column);
            self.entries[root].right = right;
            Some(root)
        } else {
            right
        };
        self.row_size[row] -= 1;
        self.remaining[column] -= 1;
        let pos = self.columns[column]
            .iter()
            .position(|&p| p == index)
            .unwrap();
        self.columns[column].remove(pos);
    }

    fn row_order(&self, row: usize) -> Vec<usize> {
        let mut pending: Vec<_> = self.row_root[row].into_iter().collect();
        let mut positions = Vec::with_capacity(self.row_size[row]);
        while let Some(index) = pending.pop() {
            positions.push(index);
            pending.extend(self.entries[index].left);
            pending.extend(self.entries[index].right);
        }
        positions
    }
}

// The reference heap compares sizes only. Equal children move from the right
// on removal, so a heap with an index tie-breaker selects different pivots.
#[derive(Default)]
struct DegreeQueue(Vec<(usize, usize)>);

impl DegreeQueue {
    fn promote(&mut self, mut hole: usize, value: (usize, usize)) {
        while hole > 0 {
            let parent = (hole - 1) / 2;
            if self.0[parent].0 <= value.0 {
                break;
            }
            self.0[hole] = self.0[parent];
            hole = parent;
        }
        self.0[hole] = value;
    }

    fn push(&mut self, value: (usize, usize)) {
        let hole = self.0.len();
        self.0.push(value);
        self.promote(hole, value);
    }

    fn pop(&mut self) -> Option<(usize, usize)> {
        let head = *self.0.first()?;
        let tail = self.0.pop().unwrap();
        if self.0.is_empty() {
            return Some(head);
        }
        let mut hole = 0;
        while 2 * hole + 1 < self.0.len() {
            let left = 2 * hole + 1;
            let right = left + 1;
            let child = if right < self.0.len() && self.0[right].0 <= self.0[left].0 {
                right
            } else {
                left
            };
            self.0[hole] = self.0[child];
            hole = child;
        }
        self.promote(hole, tail);
        Some(head)
    }
}

pub(super) fn solve(
    equations: &[Vec<(usize, i64)>],
    target: usize,
    k: u32,
    mut report: impl FnMut(Vec<(usize, u32)>),
) {
    let rows = target + 1;
    let columns = equations.len();
    let mut matrix = Matrix {
        entries: Vec::new(),
        row_root: vec![None; rows],
        row_size: vec![0; rows],
        columns: vec![Vec::new(); columns],
        remaining: vec![0; columns],
    };
    let mut rhs = vec![0; rows];
    rhs[target] = 1;
    for (column, equation) in equations.iter().enumerate() {
        for &(row, value) in equation {
            let value = value.rem_euclid(i64::from(k)) as u32;
            if value != 0 {
                matrix.insert(row, column, value);
            }
        }
    }
    let mut queue = DegreeQueue::default();
    for (j, &size) in matrix.remaining.iter().enumerate() {
        queue.push((size, j));
    }
    let mut used = vec![false; rows];
    let mut factor = Vec::new();
    let mut status = vec![0_i8; columns];
    let inverse = |a: u32| a.pow(k - 2) % k;
    while let Some((size, column)) = queue.pop() {
        let actual = matrix.remaining[column];
        if actual == 0 {
            continue;
        }
        if actual != size {
            queue.push((actual, column));
            continue;
        }
        let positions = matrix.columns[column].clone();
        let pivot = *positions
            .iter()
            .rev()
            .filter(|&&p| !used[matrix.entries[p].row])
            .min_by_key(|&&p| matrix.row_size[matrix.entries[p].row])
            .unwrap();
        let row = matrix.entries[pivot].row;
        let pivot_inverse = inverse(matrix.entries[pivot].value);
        let row_entries: Vec<_> = matrix
            .row_order(row)
            .into_iter()
            .map(|p| {
                let term = &matrix.entries[p];
                (term.column, term.value, matrix.remaining[term.column])
            })
            .collect();
        for index in positions.into_iter().rev().filter(|&p| p != pivot) {
            let row_target = matrix.entries[index].row;
            if used[row_target] {
                continue;
            }
            let scale = pivot_inverse * (k - matrix.entries[index].value);
            rhs[row_target] = (rhs[row_target] + scale * rhs[row]) % k;
            for &(j, value, _) in &row_entries {
                let add = scale * value;
                if let Some(pos) = matrix.find(row_target, j) {
                    matrix.entries[pos].value = (matrix.entries[pos].value + add) % k;
                    if matrix.entries[pos].value == 0 {
                        matrix.erase(pos);
                    }
                } else if add % k != 0 {
                    matrix.insert(row_target, j, add % k);
                }
            }
        }
        factor.push((row, column));
        status[column] = 1;
        used[row] = true;
        if factor.len() == rows.min(columns) {
            break;
        }
        for (j, _, old_size) in row_entries {
            matrix.remaining[j] -= 1;
            if matrix.remaining[j] != 0 && matrix.remaining[j] < old_size {
                queue.push((matrix.remaining[j], j));
            }
        }
    }
    if used
        .iter()
        .zip(&rhs)
        .any(|(&pivoted, &value)| !pivoted && value != 0)
    {
        return;
    }
    let mut swaps = Vec::new();
    for (i, &(row, _)) in factor.iter().enumerate().rev() {
        for entry in matrix.row_order(row) {
            let j = matrix.entries[entry].column;
            if status[j] == 0 {
                status[j] = -1;
                swaps.push((i, j));
            }
        }
    }
    let mut swaps = swaps.into_iter();
    loop {
        let mut solution = Vec::new();
        for &(row, column) in factor.iter().rev() {
            let mut sum = 0;
            for &(j, weight) in &solution {
                if let Some(entry) = matrix.find(row, j) {
                    sum += matrix.entries[entry].value * weight;
                }
            }
            let pivot = matrix.find(row, column).unwrap();
            let weight = ((rhs[row] + k - sum % k) * inverse(matrix.entries[pivot].value)) % k;
            if weight != 0 {
                solution.push((column, weight));
            }
        }
        report(solution);
        let Some((i, entering)) = swaps.next() else {
            break;
        };
        factor[i].1 = entering;
    }
}
