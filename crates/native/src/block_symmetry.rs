//! Root symmetry breaking for interchangeable blocks in a matrix with linking rows.
//! Equality of signatures proves that exchanging two blocks permutes local rows
//! and leaves every linking row, objective coefficient, and variable domain intact.
use crate::{Budget, certified_cuts::Cut, components};
use lp_ip_craft::Model;
use std::collections::BTreeMap;

type RowSignature = (u64, u64, Vec<(usize, u64)>);

#[derive(Default, PartialEq, Eq, PartialOrd, Ord)]
struct Signature {
    columns: Vec<(u8, u64, u64, u64)>,
    linking: Vec<(usize, usize, u64)>,
    rows: Vec<RowSignature>,
}

pub(crate) fn order(model: &Model, bits: usize, budget: &Budget<'_>) -> Vec<Cut> {
    let matrix = model.matrix();
    let entries = |row: usize| matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
    let mut parent: Vec<_> = (0..model.n()).collect();
    let local = |row| entries(row).len() < 16;
    for row in 0..model.m() {
        if budget.stop().is_some() {
            return Vec::new();
        }
        if local(row) {
            let mut columns = entries(row).map(|k| matrix.pattern.indices[k]);
            if let Some(first) = columns.next() {
                for j in columns {
                    let a = components::root(&mut parent, first);
                    let b = components::root(&mut parent, j);
                    parent[b] = a;
                }
            }
        }
    }
    let mut blocks = BTreeMap::<usize, Vec<usize>>::new();
    let mut position = vec![0; model.n()];
    for (j, pos) in position.iter_mut().enumerate() {
        let id = components::root(&mut parent, j);
        parent[j] = id;
        let cols = blocks.entry(id).or_default();
        *pos = cols.len();
        cols.push(j);
    }
    let scales = vec![1.; model.m()];
    let cuts = matching_orders(model, bits, budget, &blocks, &parent, &position, &scales);
    if !cuts.is_empty() || blocks.len() < 2 || budget.stop().is_some() {
        return cuts;
    }
    // Shuffled columns need a proposed correspondence. Neighbourhood colours
    // propose one; full signature comparison still certifies every permutation.
    let scales = row_scales(model);
    let colours = column_colours(model, &scales, budget);
    for columns in blocks.values_mut() {
        columns.sort_by_key(|&j| colours[j]);
        for (i, &j) in columns.iter().enumerate() {
            position[j] = i;
        }
    }
    matching_orders(model, bits, budget, &blocks, &parent, &position, &scales)
}

fn row_scales(model: &Model) -> Vec<f64> {
    let matrix = model.matrix();
    (0..model.m())
        .map(|row| {
            let range = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
            let values = &matrix.values[range];
            let max = values.iter().map(|v| v.abs()).fold(0., f64::max);
            if !max.is_normal() {
                return 1.;
            }
            let exponent = ((max.to_bits() >> 52) as i32) - 1023;
            let scale = 2.0_f64.powi(-exponent);
            let sides = [model.rows().lower[row], model.rows().upper[row]];
            if values
                .iter()
                .chain(sides.iter())
                .filter(|v| v.is_finite())
                .all(|&v| (v * scale).is_finite() && (v * scale) / scale == v)
            {
                scale
            } else {
                1.
            }
        })
        .collect()
}

fn column_colours(model: &Model, scales: &[f64], budget: &Budget<'_>) -> Vec<(usize, u64)> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    fn hash(value: impl Hash) -> u64 {
        let mut h = DefaultHasher::new();
        value.hash(&mut h);
        h.finish()
    }
    let a = model.matrix();
    let mut colours: Vec<_> = (0..model.n())
        .map(|j| {
            hash((
                model.kinds()[j],
                model.variables().lower[j].to_bits(),
                model.variables().upper[j].to_bits(),
                model.objective()[j].to_bits(),
            ))
        })
        .collect();
    let mut link = vec![usize::MAX; model.n()];
    for _ in 0..4 {
        if budget.stop().is_some() {
            break;
        }
        let mut neighbours = vec![Vec::new(); model.n()];
        for (i, &scale) in scales.iter().enumerate() {
            let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            let wide = range.len() >= 16;
            let mut row: Vec<_> = range
                .clone()
                .map(|k| {
                    (
                        colours[a.pattern.indices[k]],
                        (a.values[k] * scale).to_bits(),
                    )
                })
                .collect();
            row.sort_unstable();
            let id = hash((
                wide.then_some(i),
                (model.rows().lower[i] * scale).to_bits(),
                (model.rows().upper[i] * scale).to_bits(),
                row,
            ));
            for k in range {
                let j = a.pattern.indices[k];
                if wide {
                    link[j] = link[j].min(i);
                }
                neighbours[j].push((id, (a.values[k] * scale).to_bits()));
            }
        }
        for (colour, mut neighbour) in colours.iter_mut().zip(neighbours) {
            neighbour.sort_unstable();
            *colour = hash((*colour, neighbour));
        }
    }
    link.into_iter().zip(colours).collect()
}

fn matching_orders(
    model: &Model,
    bits: usize,
    budget: &Budget<'_>,
    blocks: &BTreeMap<usize, Vec<usize>>,
    parent: &[usize],
    position: &[usize],
    scales: &[f64],
) -> Vec<Cut> {
    let matrix = model.matrix();
    let entries = |i: usize| matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
    let local = |i| entries(i).len() < 16;
    let mut signatures = BTreeMap::new();
    for (&id, cols) in blocks {
        if cols.iter().any(|&j| {
            model.kinds()[j].is_integral()
                && model.variables().lower[j] == 0.
                && model.variables().upper[j] == 1.
        }) {
            let columns = cols
                .iter()
                .map(|&j| {
                    (
                        model.kinds()[j] as u8,
                        model.variables().lower[j].to_bits(),
                        model.variables().upper[j].to_bits(),
                        model.objective()[j].to_bits(),
                    )
                })
                .collect();
            signatures.insert(
                id,
                Signature {
                    columns,
                    ..Default::default()
                },
            );
        }
    }
    for (row, &scale) in scales.iter().enumerate() {
        if budget.stop().is_some() {
            return Vec::new();
        }
        let range = entries(row);
        if range.is_empty() {
            continue;
        }
        if local(row) {
            let id = parent[matrix.pattern.indices[range.start]];
            if let Some(key) = signatures.get_mut(&id) {
                let mut terms: Vec<_> = range
                    .map(|k| {
                        (
                            position[matrix.pattern.indices[k]],
                            (matrix.values[k] * scale).to_bits(),
                        )
                    })
                    .collect();
                terms.sort_unstable();
                key.rows.push((
                    (model.rows().lower[row] * scale).to_bits(),
                    (model.rows().upper[row] * scale).to_bits(),
                    terms,
                ));
            }
        } else {
            for k in range {
                let j = matrix.pattern.indices[k];
                if let Some(key) = signatures.get_mut(&parent[j]) {
                    key.linking
                        .push((row, position[j], (matrix.values[k] * scale).to_bits()));
                }
            }
        }
    }
    let mut peers = BTreeMap::<Signature, Vec<Vec<usize>>>::new();
    for (id, mut key) in signatures {
        key.rows.sort_unstable();
        key.linking.sort_unstable();
        let word: Vec<_> = blocks[&id]
            .iter()
            .copied()
            .filter(|&j| {
                model.kinds()[j].is_integral()
                    && model.variables().lower[j] == 0.
                    && model.variables().upper[j] == 1.
            })
            .take(bits)
            .collect();
        peers.entry(key).or_default().push(word);
    }
    let mut cuts = Vec::new();
    for words in peers.values_mut() {
        words.sort_unstable();
        for pair in words.windows(2) {
            // Sorting the entire binary word also orders each of its prefixes.
            for end in 1..=pair[0].len() {
                let mut terms = Vec::with_capacity(2 * end);
                for (i, (&a, &b)) in pair[0][..end].iter().zip(&pair[1][..end]).enumerate() {
                    let w = (1u32 << (end - 1 - i)) as f64;
                    terms.extend([(a, -w), (b, w)]);
                }
                terms.sort_unstable_by_key(|t| t.0);
                cuts.push(Cut {
                    terms,
                    rhs: 0.,
                    family: "block_symmetry",
                });
            }
        }
    }
    cuts
}
