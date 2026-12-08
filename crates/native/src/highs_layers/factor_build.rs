// Serial square-basis assembly ported from HFactor::buildSimple,
// HFactor::buildKernel and HFactor::buildFinish in HiGHS 1.16.0.
// Pin 06bd91ac81e83f29c36d9bbc99c5966e8882f180. See LICENSE-HiGHS.

use super::{Factor, Orientation, SparseMatrix};
use std::collections::VecDeque;

type Entry = (usize, f64);

#[derive(Debug)]
pub struct FactorBuild {
    pub factor: Factor,
    pub basics: Vec<usize>,
    pub ticks: f64,
}

#[derive(Default)]
struct Column {
    active: Vec<Entry>,
    inactive: Vec<Entry>,
    minimum: f64,
}

impl Column {
    fn set_minimum(&mut self, threshold: f64, tolerance: f64) {
        self.minimum =
            (self.active.iter().map(|e| e.1.abs()).fold(0., f64::max) * threshold).max(tolerance);
    }

    fn delete(&mut self, row: usize) -> f64 {
        let pos = self.active.iter().position(|e| e.0 == row).unwrap();
        self.active.swap_remove(pos).1
    }
}

struct Buckets {
    at: Vec<VecDeque<usize>>,
    sizes: Vec<usize>,
}

impl Buckets {
    fn new(n: usize) -> Self {
        Self {
            at: vec![VecDeque::new(); n + 1],
            sizes: vec![0; n],
        }
    }
    fn add(&mut self, index: usize, count: usize) {
        self.sizes[index] = count;
        self.at[count].push_front(index);
    }
    fn remove(&mut self, index: usize) {
        let bucket = &mut self.at[self.sizes[index]];
        let pos = bucket.iter().position(|&x| x == index).unwrap();
        bucket.remove(pos);
    }
    fn reorder(&mut self, index: usize, size: usize) {
        if self.sizes[index] != size {
            self.remove(index);
            self.add(index, size);
        }
    }
}

struct Kernel {
    rows: Vec<Vec<usize>>,
    columns: Vec<Column>,
    row_buckets: Buckets,
    column_buckets: Buckets,
    search_work: usize,
    fill_work: usize,
    elimination_work: usize,
}

impl Kernel {
    fn choose(&mut self, remaining: usize) -> Option<(usize, usize)> {
        if let Some(&column) = self.column_buckets.at[1].front() {
            return Some((self.columns[column].active[0].0, column));
        }
        if let Some(&row) = self.row_buckets.at[1].front() {
            return Some((row, self.rows[row][0]));
        }
        let limit = remaining.min(8);
        let worst = self.rows.len() * self.columns.len();
        let mut merit = worst;
        let mut examined = 0;
        let mut selected = None;
        let mut stop = false;
        for count in 2..=self.rows.len() {
            for &j in &self.column_buckets.at[count] {
                let col = &self.columns[j];
                for &(i, v) in &col.active {
                    let row_count = self.rows[i].len();
                    let score = (count - 1) * (row_count - 1);
                    if v.abs() >= col.minimum && score < merit {
                        selected = Some((i, j));
                        merit = score;
                        stop |= row_count < count;
                    }
                }
                stop |= examined >= limit && merit < worst;
                examined += 1;
                if stop {
                    break;
                }
                self.search_work += count;
            }
            // The reference still visits the first eligible row in this bucket
            // when the column loop says the search can stop.
            for &i in &self.row_buckets.at[count] {
                for &j in &self.rows[i] {
                    let col = &self.columns[j];
                    let score = (count - 1) * (col.active.len() - 1);
                    if score < merit {
                        let v = col.active.iter().find(|x| x.0 == i).unwrap().1;
                        if v.abs() >= col.minimum {
                            selected = Some((i, j));
                            merit = score;
                            stop |= col.active.len() <= count;
                        }
                    }
                }
                stop |= examined >= limit && merit < worst;
                examined += 1;
                if stop {
                    break;
                }
            }
            self.search_work += count;
            if stop {
                break;
            }
        }
        selected
    }

    fn eliminate(
        &mut self,
        row: usize,
        pivot_column: usize,
        threshold: f64,
        tolerance: f64,
    ) -> Option<Pivot> {
        let diagonal = self.columns[pivot_column].delete(row);
        remove_from_row(&mut self.rows[row], pivot_column);
        self.column_buckets.remove(pivot_column);
        self.row_buckets.remove(row);
        if diagonal.abs() < tolerance {
            if self.rows[row].is_empty() {
                self.column_buckets
                    .add(pivot_column, self.columns[pivot_column].active.len());
            } else {
                for &(i, _) in &self.columns[pivot_column].active {
                    remove_from_row(&mut self.rows[i], pivot_column);
                    self.row_buckets.reorder(i, self.rows[i].len());
                }
                self.columns[pivot_column].active.clear();
                self.columns[pivot_column].inactive.clear();
                self.row_buckets.add(row, self.rows[row].len());
            }
            return None;
        }

        let lower: Vec<_> = self.columns[pivot_column]
            .active
            .iter()
            .map(|&(i, v)| (i, v / diagonal))
            .collect();
        let upper: Vec<_> = self.columns[pivot_column]
            .inactive
            .iter()
            .rev()
            .copied()
            .collect();
        self.fill_work += 2 * lower.len() + upper.len();
        let mut marks = vec![None; self.rows.len()];
        for &(i, value) in &lower {
            marks[i] = Some(value);
            remove_from_row(&mut self.rows[i], pivot_column);
        }
        for j in std::mem::take(&mut self.rows[row]) {
            let col = &mut self.columns[j];
            let value = col.delete(row);
            col.inactive.push((row, value));
            let mut fill = lower.len();
            let mut cancellation = false;
            for (i, x) in &mut col.active {
                if let Some(l) = marks[*i].take() {
                    fill -= 1;
                    *x -= value * l;
                    if x.abs() < 1e-14 {
                        *x = 0.;
                        cancellation = true;
                    }
                }
            }
            self.elimination_work += lower.len() + fill * 2;
            if cancellation {
                col.active.retain(|&(i, x)| {
                    if x == 0. {
                        remove_from_row(&mut self.rows[i], j);
                    }
                    x != 0.
                });
            }
            for &(i, l) in &lower {
                if marks[i].is_some() {
                    col.active.push((i, -value * l));
                    self.rows[i].push(j);
                }
                marks[i] = Some(l);
            }
            col.set_minimum(threshold, tolerance);
            self.column_buckets.reorder(j, col.active.len());
        }
        for &(i, _) in &lower {
            self.row_buckets.reorder(i, self.rows[i].len());
        }
        Some(Pivot {
            column: pivot_column,
            row,
            diagonal,
            lower,
            upper,
        })
    }
}

fn remove_from_row(row: &mut Vec<usize>, column: usize) {
    let index = row.iter().position(|&v| v == column).unwrap();
    row.swap_remove(index);
}

struct Pivot {
    column: usize,
    row: usize,
    diagonal: f64,
    lower: Vec<Entry>,
    upper: Vec<Entry>,
}

struct SimpleAssembly {
    pivots: Vec<Pivot>,
    source: Vec<Vec<Entry>>,
    counts: Vec<i32>,
    work: Vec<usize>,
    ticks: f64,
}

fn assemble_simple(a: &SparseMatrix, basics: &[usize]) -> SimpleAssembly {
    let mut columns = Vec::with_capacity(a.rows);
    let mut pivots = Vec::new();
    let mut count = vec![0; a.rows];
    let mut work = Vec::new();
    let mut total = 0;
    for (column, &variable) in basics.iter().enumerate() {
        let entries: Vec<_> = if variable < a.columns {
            (a.start[variable]..a.start[variable + 1])
                .map(|k| (a.index[k], a.value[k]))
                .collect()
        } else {
            vec![(variable - a.columns, 1.)]
        };
        if entries.len() == 1 && entries[0].1 == 1. && count[entries[0].0] >= 0 {
            let row = entries[0].0;
            pivots.push(Pivot {
                column,
                row,
                diagonal: 1.,
                lower: vec![],
                upper: vec![],
            });
            count[row] = -(a.rows as i32);
            columns.push(Vec::new());
        } else {
            for &(i, _) in &entries {
                count[i] += 1;
            }
            total += entries.len();
            work.push(column);
            columns.push(entries);
        }
    }
    let mut ticks = (total * 60 + pivots.len() * 80) as f64;
    let mut searched = 0;
    let mut saved = 0;
    loop {
        let previous = work.len();
        work.retain(|&column| {
            let entries = &columns[column];
            searched += entries.len();
            let mut candidate = None;
            let mut active = 0;
            let mut singleton_row = false;
            for (k, &(i, _)) in entries.iter().enumerate() {
                if count[i] > 0 {
                    candidate = Some(k);
                    active += 1;
                    if count[i] == 1 {
                        singleton_row = true;
                        break;
                    }
                }
            }
            if !singleton_row && active != 1 {
                return true;
            }
            let k = candidate.unwrap();
            let (row, diagonal) = entries[k];
            let reciprocal = 1. / diagonal;
            let mut lower = Vec::new();
            let mut upper = Vec::new();
            for (p, &(i, x)) in entries.iter().enumerate() {
                if p == k {
                    continue;
                }
                if singleton_row && count[i] > 0 {
                    lower.push((i, x * reciprocal));
                } else {
                    upper.push((i, x));
                }
                if singleton_row {
                    count[i] -= 1;
                }
            }
            saved += 1 + lower.len() + upper.len();
            count[row] = 0;
            pivots.push(Pivot {
                column,
                row,
                diagonal,
                lower,
                upper,
            });
            false
        });
        if previous == work.len() {
            break;
        }
    }
    ticks += (searched * 20 + saved * 80) as f64;
    SimpleAssembly {
        pivots,
        source: columns,
        counts: count,
        work,
        ticks,
    }
}

impl Factor {
    /// Factor a full-rank square basis. The initial singleton scan and the
    /// linked-count Markowitz search preserve the pinned order of choices.
    pub fn build(
        a: &SparseMatrix,
        basics: &[usize],
        threshold: f64,
        tolerance: f64,
    ) -> Option<FactorBuild> {
        let n = a.rows;
        if a.orientation != Orientation::Columnwise || n != basics.len() {
            return None;
        }
        let SimpleAssembly {
            mut pivots,
            source,
            counts,
            work,
            ticks: initial_ticks,
        } = assemble_simple(a, basics);
        let mut kernel = Kernel {
            rows: vec![vec![]; n],
            columns: (0..n).map(|_| Column::default()).collect(),
            row_buckets: Buckets::new(n),
            column_buckets: Buckets::new(n),
            search_work: 0,
            fill_work: 0,
            elimination_work: 0,
        };
        let mut row_storage = 0;
        for (i, &count) in counts.iter().enumerate() {
            if count > 0 {
                row_storage += count as usize * 2;
                kernel.row_buckets.add(i, count as usize);
            }
        }
        let mut column_storage = 0;
        for &j in &work {
            let col = &mut kernel.columns[j];
            column_storage += source[j].len() * 2;
            for &(i, v) in &source[j] {
                if counts[i] > 0 {
                    kernel.rows[i].push(j);
                    col.active.push((i, v));
                } else {
                    col.inactive.push((i, v));
                }
            }
            col.set_minimum(threshold, tolerance);
            kernel.column_buckets.add(j, col.active.len());
        }
        let mut remaining = work.len();
        while remaining > 0 {
            let (row, col) = kernel.choose(remaining - 1)?;
            if let Some(pivot) = kernel.eliminate(row, col, threshold, tolerance) {
                pivots.push(pivot);
                remaining -= 1;
            }
        }
        let ticks = initial_ticks
            + ((n + work.len() + column_storage) * 40 + row_storage * 20) as f64
            + (kernel.search_work * 20 + kernel.fill_work * 160 + kernel.elimination_work * 80)
                as f64;
        Some(Self::finish(pivots, basics, ticks))
    }

    fn finish(pivots: Vec<Pivot>, basics: &[usize], ticks: f64) -> FactorBuild {
        let n = basics.len();
        let mut order = vec![0; n];
        let mut lookup = vec![0; n];
        let mut pivot_index = Vec::with_capacity(n);
        let mut pivot_value = Vec::with_capacity(n);
        let mut l_start = vec![0];
        let mut l_index = Vec::new();
        let mut l_value = Vec::new();
        let mut u_start = Vec::with_capacity(n);
        let mut u_end = Vec::with_capacity(n);
        let mut u_index = Vec::new();
        let mut u_value = Vec::new();
        for (s, p) in pivots.iter().enumerate() {
            lookup[p.row] = s;
            order[p.row] = basics[p.column];
            pivot_index.push(p.row as i32);
            pivot_value.push(p.diagonal);
            for &(i, v) in &p.lower {
                l_index.push(i);
                l_value.push(v);
            }
            l_start.push(l_index.len());
            u_start.push(u_index.len());
            for &(i, v) in &p.upper {
                u_index.push(i);
                u_value.push(v);
            }
            u_end.push(u_index.len());
        }
        let (lr_start, _, lr_index, lr_value) = transpose(
            &lookup,
            &pivot_index,
            &l_start,
            &l_start[1..],
            &l_index,
            &l_value,
            0,
        );
        let ur_space = vec![5; n];
        let (ur_start, ur_end, ur_index, ur_value) = transpose(
            &lookup,
            &pivot_index,
            &u_start,
            &u_end,
            &u_index,
            &u_value,
            5,
        );
        let ticks = ticks + (n * 80 + (l_index.len() + u_index.len()) * 60) as f64;
        let u_entries = u_index.len() as i64;
        FactorBuild {
            factor: Factor {
                l_pivot_index: pivot_index.clone(),
                l_pivot_lookup: lookup.clone(),
                l_start,
                l_index,
                l_value,
                lr_start,
                lr_index,
                lr_value,
                u_pivot_lookup: lookup,
                u_pivot_index: pivot_index,
                u_pivot_value: pivot_value,
                u_start,
                u_end,
                u_index,
                u_value,
                ur_start,
                ur_end,
                ur_space,
                ur_index,
                ur_value,
                pf_start: vec![0],
                pf_index: vec![],
                pf_value: vec![],
                pf_pivot_index: vec![],
                pf_pivot_value: vec![],
                u_entries,
            },
            basics: order,
            ticks,
        }
    }
}

fn transpose(
    lookup: &[usize],
    pivots: &[i32],
    start: &[usize],
    end: &[usize],
    index: &[usize],
    value: &[f64],
    slack: usize,
) -> (Vec<usize>, Vec<usize>, Vec<usize>, Vec<f64>) {
    let n = lookup.len();
    let mut row_start = vec![0; n + 1];
    for &i in index {
        row_start[lookup[i] + 1] += 1;
    }
    for j in 0..n {
        row_start[j + 1] += row_start[j] + slack;
    }
    let mut row_index = vec![0; row_start[n]];
    let mut row_value = vec![0.; row_start[n]];
    let mut last = row_start[..n].to_vec();
    for (i, &pivot) in pivots.iter().enumerate() {
        for k in start[i]..end[i] {
            let p = &mut last[lookup[index[k]]];
            row_index[*p] = pivot as usize;
            row_value[*p] = value[k];
            *p += 1;
        }
    }
    if slack != 0 {
        row_start.pop();
    }
    (row_start, last, row_index, row_value)
}
