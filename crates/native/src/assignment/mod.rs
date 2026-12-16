//! Checked local search for assigning items to bins.
//!
//! An [`AssignmentModel`] covers bin packing, graph colouring, generalized
//! assignment, p-median and single-source facility location, multiple
//! knapsacks and grouping problems: eligible item–bin pairs with costs,
//! capacity vectors with optional minimum loads, same-bin conflicts, limits on
//! distinct item classes per bin, bin opening costs and bounds on the number
//! of open bins, optional items, same-bin pair weights and a product of two
//! linear assignment sums. Every returned assignment is checked against the
//! original data and its objective is recomputed in item order, exactly in
//! 128-bit integers when all data are integral.
mod colouring;
mod open_set;
mod search;

use std::collections::HashSet;
use std::fmt;
use std::time::Instant;

use lp_ip_craft::CancellationToken;

use crate::selection::Neumaier;
pub(crate) use crate::selection::Random;

pub const MAX_DIMENSIONS: usize = 8;
/// Dense per-pair tables are kept up to this many item–bin entries.
pub const MAX_DENSE_PAIRS: usize = 20_000_000;
pub const MAX_ITEMS: usize = 1_000_000;
pub const MAX_BINS: usize = 1_000_000;
const EXACT_LIMIT: f64 = 9_007_199_254_740_992.0;
pub const UNASSIGNED: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub enum AssignmentError {
    InvalidInput(String),
}

impl fmt::Display for AssignmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for AssignmentError {}

fn invalid(reason: impl Into<String>) -> AssignmentError {
    AssignmentError::InvalidInput(reason.into())
}

/// Input data in the caller's item and bin indices.
#[derive(Clone, Debug, Default)]
pub struct AssignmentData {
    pub model_id: String,
    pub maximize: bool,
    pub item_ids: Vec<u64>,
    pub bin_ids: Vec<u64>,
    /// Sparse eligibility, CSR by item: `item_ptr`, `pair_bin`, `pair_cost`.
    /// Leave `item_ptr` empty to make every bin eligible.
    pub item_ptr: Vec<usize>,
    pub pair_bin: Vec<usize>,
    pub pair_cost: Vec<f64>,
    /// Dense item-major costs when every bin is eligible; empty means zero.
    pub dense_cost: Vec<f64>,
    pub dimensions: usize,
    /// Item-major weights, `items * dimensions`.
    pub weights: Vec<f64>,
    /// Bin-major capacities, `bins * dimensions`; infinite entries allowed.
    pub capacity: Vec<f64>,
    /// Bin-major minimum loads, empty or `bins * dimensions`.
    pub min_load: Vec<f64>,
    /// Per item: may stay unassigned. Empty means all items are mandatory.
    pub optional: Vec<bool>,
    /// Cost of leaving an optional item unassigned. Empty means zero.
    pub unassigned_cost: Vec<f64>,
    /// Cost of a bin that holds at least one item. Empty means zero.
    pub open_cost: Vec<f64>,
    pub min_open: usize,
    pub max_open: usize,
    /// Pairs of items that must not share a bin.
    pub conflicts: Vec<(usize, usize)>,
    /// Item classes and the most distinct classes per bin.
    pub classes: Vec<u32>,
    pub max_classes: Vec<u32>,
    /// Objective terms `w` for every pair of items in the same bin.
    pub pair_weights: Vec<(usize, usize, f64)>,
    /// Dense symmetric same-bin weights, `items * items`, or empty.
    pub dense_pair_weights: Vec<f64>,
    /// Objective term `(sum_i A[i][b_i]) * (sum_i B[i][b_i])`, item-major.
    pub product_a: Vec<f64>,
    pub product_b: Vec<f64>,
}

impl AssignmentData {
    fn colouring_ineligibility(&self) -> Option<&'static str> {
        if self.maximize {
            Some("the objective must minimize the number of colours")
        } else if self.dimensions != 0 {
            Some("load dimensions are unsupported")
        } else if !self.item_ptr.is_empty() {
            Some("use implicit eligibility so every vertex can take every colour")
        } else if !self.dense_cost.is_empty() {
            Some("omit dense assignment costs")
        } else if self.min_open != 0 || self.max_open < self.bin_ids.len() {
            Some("opening bounds must allow any number of colours")
        } else if self.optional.iter().any(|&value| value) {
            Some("every vertex must be mandatory")
        } else if self.open_cost.len() != self.bin_ids.len()
            || self.open_cost.iter().any(|&cost| cost != 1.0)
        {
            Some("supply an opening cost of one for every colour")
        } else if !self.classes.is_empty() {
            Some("class constraints are unsupported")
        } else if !self.pair_weights.is_empty() || !self.dense_pair_weights.is_empty() {
            Some("same-bin pair weights are unsupported")
        } else if !self.product_a.is_empty() || !self.product_b.is_empty() {
            Some("product objective terms are unsupported")
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub(crate) enum Pairs {
    None,
    Dense(Vec<f64>),
    Sparse {
        ptr: Vec<usize>,
        adj: Vec<usize>,
        val: Vec<f64>,
    },
}

/// A validated, immutable model with derived lookup tables.
#[derive(Debug)]
pub struct AssignmentModel {
    pub(crate) data: AssignmentData,
    pub(crate) n: usize,
    pub(crate) m: usize,
    pub(crate) sign: f64,
    /// Internal minimization cost per item–bin pair when dense; `INFINITY`
    /// marks an ineligible pair.
    pub(crate) cost: Option<Vec<f64>>,
    implicit_colouring: bool,
    /// Eligible bins per item, sorted, with internal costs.
    pub(crate) elig_ptr: Vec<usize>,
    pub(crate) elig_bin: Vec<usize>,
    pub(crate) elig_cost: Vec<f64>,
    pub(crate) open_cost: Vec<f64>,
    pub(crate) unassigned: Vec<f64>,
    pub(crate) conf_ptr: Vec<usize>,
    pub(crate) conf_adj: Vec<usize>,
    pub(crate) pairs: Pairs,
    pub(crate) product: bool,
    pub(crate) class_count: usize,
    pub(crate) integral: bool,
    /// Capacity scale per bin and dimension, for relative overload.
    pub(crate) scale: Vec<f64>,
}

fn integral(value: f64) -> bool {
    !value.is_finite() || (value.fract() == 0.0 && value.abs() <= EXACT_LIMIT)
}

impl AssignmentModel {
    pub fn new(data: AssignmentData) -> Result<Self, AssignmentError> {
        let n = data.item_ids.len();
        let m = data.bin_ids.len();
        if data.model_id.is_empty() || data.model_id.len() > 4096 {
            return Err(invalid("model_id must contain 1 to 4096 bytes"));
        }
        if n == 0 || n > MAX_ITEMS || m == 0 || m > MAX_BINS {
            return Err(invalid(
                "an assignment model needs 1 to 10^6 items and bins",
            ));
        }
        let unique = |ids: &[u64]| ids.iter().collect::<HashSet<_>>().len() == ids.len();
        if !unique(&data.item_ids) || !unique(&data.bin_ids) {
            return Err(invalid("item and bin IDs must be unique"));
        }
        let d = data.dimensions;
        if d > MAX_DIMENSIONS {
            return Err(invalid(format!(
                "at most {MAX_DIMENSIONS} capacity dimensions"
            )));
        }
        if data.weights.len() != n * d || data.capacity.len() != m * d {
            return Err(invalid(
                "weights and capacity must match items, bins and dimensions",
            ));
        }
        if !data.min_load.is_empty() && data.min_load.len() != m * d {
            return Err(invalid(
                "min_load must be empty or match bins and dimensions",
            ));
        }
        if data.weights.iter().any(|w| !w.is_finite() || *w < 0.0)
            || data.capacity.iter().any(|c| c.is_nan() || *c < 0.0)
            || data.min_load.iter().any(|c| !c.is_finite() || *c < 0.0)
        {
            return Err(invalid(
                "weights, capacities and minimum loads must be nonnegative",
            ));
        }
        let check_len = |v: &[f64], len: usize, what: &str| {
            if !v.is_empty() && v.len() != len {
                Err(invalid(format!(
                    "{what} must be empty or have {len} entries"
                )))
            } else if v.iter().any(|x| !x.is_finite()) {
                Err(invalid(format!("{what} must be finite")))
            } else {
                Ok(())
            }
        };
        check_len(&data.unassigned_cost, n, "unassigned_cost")?;
        check_len(&data.open_cost, m, "open_cost")?;
        if !data.optional.is_empty() && data.optional.len() != n {
            return Err(invalid("optional must be empty or have one entry per item"));
        }
        if data.min_open > data.max_open || data.min_open > m {
            return Err(invalid(
                "open bin bounds must satisfy min_open <= max_open, min_open <= bins",
            ));
        }
        if data
            .conflicts
            .iter()
            .any(|&(i, j)| i >= n || j >= n || i == j)
        {
            return Err(invalid("conflicts must join two different items"));
        }
        if !data.classes.is_empty() {
            if data.classes.len() != n || data.max_classes.len() != m {
                return Err(invalid(
                    "classes need one entry per item and max_classes one per bin",
                ));
            }
        } else if !data.max_classes.is_empty() {
            return Err(invalid("max_classes requires classes"));
        }
        let class_count = data
            .classes
            .iter()
            .map(|&c| c as usize + 1)
            .max()
            .unwrap_or(0);
        if class_count > 0 && m.saturating_mul(class_count) > MAX_DENSE_PAIRS {
            return Err(invalid("bins times classes exceeds the host cap"));
        }
        if data
            .pair_weights
            .iter()
            .any(|&(i, j, w)| i >= n || j >= n || i == j || !w.is_finite())
        {
            return Err(invalid(
                "pair weights must join two different items with finite weights",
            ));
        }
        if !data.dense_pair_weights.is_empty() {
            if data.dense_pair_weights.len() != n * n || !data.pair_weights.is_empty() {
                return Err(invalid(
                    "dense pair weights need items*items entries and no sparse pairs",
                ));
            }
            if data.dense_pair_weights.iter().any(|w| !w.is_finite()) {
                return Err(invalid("pair weights must be finite"));
            }
            for i in 0..n {
                for j in 0..i {
                    if data.dense_pair_weights[i * n + j] != data.dense_pair_weights[j * n + i] {
                        return Err(invalid("dense pair weights must be symmetric"));
                    }
                }
            }
        }
        let product = !data.product_a.is_empty() || !data.product_b.is_empty();
        if product
            && (data.product_a.len() != n * m
                || data.product_b.len() != n * m
                || data
                    .product_a
                    .iter()
                    .chain(&data.product_b)
                    .any(|v| !v.is_finite()))
        {
            return Err(invalid(
                "product terms need finite items*bins entries in both A and B",
            ));
        }
        let sign = if data.maximize { -1.0 } else { 1.0 };
        // Eligibility and costs.
        let implicit_colouring =
            n.saturating_mul(m) > MAX_DENSE_PAIRS && data.colouring_ineligibility().is_none();
        let (elig_ptr, elig_bin, elig_cost_raw) = if implicit_colouring {
            (Vec::new(), Vec::new(), Vec::new())
        } else if data.item_ptr.is_empty() {
            if n.saturating_mul(m) > MAX_DENSE_PAIRS {
                return Err(invalid(
                    "all-eligible models are limited to 2*10^7 item-bin pairs",
                ));
            }
            check_len(&data.dense_cost, n * m, "dense_cost")?;
            let ptr: Vec<usize> = (0..=n).map(|i| i * m).collect();
            let bins: Vec<usize> = (0..n).flat_map(|_| 0..m).collect();
            let costs = if data.dense_cost.is_empty() {
                vec![0.0; n * m]
            } else {
                data.dense_cost.clone()
            };
            (ptr, bins, costs)
        } else {
            if !data.dense_cost.is_empty() {
                return Err(invalid("use either sparse pairs or dense_cost"));
            }
            if data.item_ptr.len() != n + 1
                || data.item_ptr[0] != 0
                || data.item_ptr[n] != data.pair_bin.len()
                || data.pair_bin.len() != data.pair_cost.len()
                || data.item_ptr.windows(2).any(|w| w[0] > w[1])
            {
                return Err(invalid("eligible pairs must be a consistent CSR by item"));
            }
            for i in 0..n {
                let bins = &data.pair_bin[data.item_ptr[i]..data.item_ptr[i + 1]];
                if bins.iter().any(|&b| b >= m) || bins.windows(2).any(|w| w[0] >= w[1]) {
                    return Err(invalid(format!(
                        "item {i}: eligible bins must be sorted, unique and in range"
                    )));
                }
            }
            if data.pair_cost.iter().any(|c| !c.is_finite()) {
                return Err(invalid("pair costs must be finite"));
            }
            (
                data.item_ptr.clone(),
                data.pair_bin.clone(),
                data.pair_cost.clone(),
            )
        };
        let elig_cost: Vec<f64> = elig_cost_raw.iter().map(|c| sign * c).collect();
        let cost = if n.saturating_mul(m) <= MAX_DENSE_PAIRS {
            let mut dense = vec![f64::INFINITY; n * m];
            for i in 0..n {
                for e in elig_ptr[i]..elig_ptr[i + 1] {
                    dense[i * m + elig_bin[e]] = elig_cost[e];
                }
            }
            Some(dense)
        } else {
            None
        };
        if product && cost.is_none() {
            return Err(invalid(
                "product terms are limited to 2*10^7 item-bin pairs",
            ));
        }
        let open_cost = if data.open_cost.is_empty() {
            vec![0.0; m]
        } else {
            data.open_cost.iter().map(|c| sign * c).collect()
        };
        let unassigned = if data.unassigned_cost.is_empty() {
            vec![0.0; n]
        } else {
            data.unassigned_cost.iter().map(|c| sign * c).collect()
        };
        let (conf_ptr, conf_adj) = crate::graph::undirected_csr(n, &data.conflicts);
        let pairs = if !data.dense_pair_weights.is_empty() {
            Pairs::Dense(data.dense_pair_weights.iter().map(|w| sign * w).collect())
        } else if !data.pair_weights.is_empty() {
            let mut list: Vec<(usize, usize, f64)> = data
                .pair_weights
                .iter()
                .flat_map(|&(i, j, w)| [(i, j, sign * w), (j, i, sign * w)])
                .collect();
            list.sort_unstable_by_key(|a| (a.0, a.1));
            let mut ptr = vec![0; n + 1];
            let mut adj = Vec::new();
            let mut val: Vec<f64> = Vec::new();
            let mut last = None;
            for (i, j, w) in list {
                if last == Some((i, j)) {
                    *val.last_mut().expect("entry") += w;
                    continue;
                }
                last = Some((i, j));
                adj.push(j);
                val.push(w);
                ptr[i + 1] = adj.len();
            }
            for i in 0..n {
                ptr[i + 1] = ptr[i + 1].max(ptr[i]);
            }
            Pairs::Sparse { ptr, adj, val }
        } else {
            Pairs::None
        };
        let integral = elig_cost_raw.iter().copied().all(integral)
            && data.open_cost.iter().copied().all(integral)
            && data.unassigned_cost.iter().copied().all(integral)
            && data.weights.iter().copied().all(integral)
            && data.capacity.iter().copied().all(integral)
            && data.min_load.iter().copied().all(integral)
            && data.pair_weights.iter().all(|p| integral(p.2))
            && data.dense_pair_weights.iter().copied().all(integral)
            && data
                .product_a
                .iter()
                .chain(&data.product_b)
                .copied()
                .all(integral);
        let scale = data
            .capacity
            .iter()
            .enumerate()
            .map(|(k, &c)| {
                let lo = data.min_load.get(k).copied().unwrap_or(0.0);
                if c.is_finite() {
                    c.max(lo).max(1e-9)
                } else {
                    lo.max(1.0)
                }
            })
            .collect();
        Ok(Self {
            n,
            m,
            sign,
            cost,
            implicit_colouring,
            elig_ptr,
            elig_bin,
            elig_cost,
            open_cost,
            unassigned,
            conf_ptr,
            conf_adj,
            pairs,
            product,
            class_count,
            integral,
            scale,
            data,
        })
    }

    pub fn items(&self) -> usize {
        self.n
    }

    pub fn bins(&self) -> usize {
        self.m
    }

    pub fn is_integral(&self) -> bool {
        self.integral
    }

    pub fn bin_ids(&self) -> &[u64] {
        &self.data.bin_ids
    }

    pub(crate) fn optional(&self, i: usize) -> bool {
        self.data.optional.get(i).copied().unwrap_or(false)
    }

    pub(crate) fn eligible(&self, i: usize) -> (&[usize], &[f64]) {
        let range = self.elig_ptr[i]..self.elig_ptr[i + 1];
        (&self.elig_bin[range.clone()], &self.elig_cost[range])
    }

    /// Internal cost of item i in bin b, `None` when ineligible.
    pub(crate) fn cost(&self, i: usize, b: usize) -> Option<f64> {
        if self.implicit_colouring {
            return Some(0.0);
        }
        match &self.cost {
            Some(dense) => {
                let c = dense[i * self.m + b];
                c.is_finite().then_some(c)
            }
            None => {
                let (bins, costs) = self.eligible(i);
                bins.binary_search(&b).ok().map(|k| costs[k])
            }
        }
    }

    pub(crate) fn conflicts(&self, i: usize) -> &[usize] {
        &self.conf_adj[self.conf_ptr[i]..self.conf_ptr[i + 1]]
    }

    pub(crate) fn weight(&self, i: usize) -> &[f64] {
        let d = self.data.dimensions;
        &self.data.weights[i * d..(i + 1) * d]
    }

    pub(crate) fn pair(&self, i: usize, j: usize) -> f64 {
        match &self.pairs {
            Pairs::None => 0.0,
            Pairs::Dense(w) => w[i * self.n + j],
            Pairs::Sparse { ptr, adj, val } => adj[ptr[i]..ptr[i + 1]]
                .binary_search(&j)
                .map_or(0.0, |k| val[ptr[i] + k]),
        }
    }

    pub(crate) fn has_pairs(&self) -> bool {
        !matches!(self.pairs, Pairs::None)
    }

    pub(crate) fn product_terms(&self, i: usize, b: usize) -> (f64, f64) {
        let k = i * self.m + b;
        (self.data.product_a[k], self.data.product_b[k])
    }

    /// Independent check of an assignment. Returns the objective in the
    /// original sense or the first violated condition.
    pub fn check(&self, assign: &[u32]) -> Result<f64, String> {
        let (n, m) = (self.n, self.m);
        let d = &self.data;
        let dims = d.dimensions;
        if assign.len() != n {
            return Err("assignment has the wrong length".into());
        }
        let mut load: Vec<Neumaier> = Vec::new();
        load.resize_with(m * dims, Neumaier::default);
        let mut count = vec![0usize; m];
        let mut exact_load = vec![0i128; if self.integral { m * dims } else { 0 }];
        for (i, &b) in assign.iter().enumerate() {
            if b == UNASSIGNED {
                if !self.optional(i) {
                    return Err(format!("item {} is not assigned", d.item_ids[i]));
                }
                continue;
            }
            let b = b as usize;
            if b >= m || self.cost(i, b).is_none() {
                return Err(format!(
                    "item {} is not eligible for its bin",
                    d.item_ids[i]
                ));
            }
            count[b] += 1;
            for (k, &w) in self.weight(i).iter().enumerate() {
                if self.integral {
                    exact_load[b * dims + k] += w as i128;
                } else {
                    load[b * dims + k].add(w);
                }
            }
        }
        for b in 0..m {
            for k in 0..dims {
                let cap = d.capacity[b * dims + k];
                let lo = d.min_load.get(b * dims + k).copied().unwrap_or(0.0);
                if self.integral {
                    let l = exact_load[b * dims + k];
                    if (cap.is_finite() && l > cap as i128) || l < lo as i128 {
                        return Err(format!(
                            "bin {} load {l} outside [{lo}, {cap}]",
                            d.bin_ids[b]
                        ));
                    }
                } else {
                    let l = load[b * dims + k].value();
                    let tol = 1e-9 * cap.abs().max(lo).max(1.0);
                    if (cap.is_finite() && l > cap + tol) || l < lo - tol {
                        return Err(format!(
                            "bin {} load {l} outside [{lo}, {cap}]",
                            d.bin_ids[b]
                        ));
                    }
                }
            }
        }
        let open = count.iter().filter(|&&c| c > 0).count();
        if open < d.min_open || open > d.max_open {
            return Err(format!(
                "{open} open bins outside [{}, {}]",
                d.min_open, d.max_open
            ));
        }
        for &(i, j) in &d.conflicts {
            if assign[i] != UNASSIGNED && assign[i] == assign[j] {
                return Err(format!(
                    "conflicting items {} and {} share a bin",
                    d.item_ids[i], d.item_ids[j]
                ));
            }
        }
        if !d.classes.is_empty() {
            let mut seen: Vec<HashSet<u32>> = vec![HashSet::new(); m];
            for (i, &b) in assign.iter().enumerate() {
                if b != UNASSIGNED {
                    seen[b as usize].insert(d.classes[i]);
                }
            }
            for (b, classes) in seen.iter().enumerate() {
                if classes.len() > d.max_classes[b] as usize {
                    return Err(format!("bin {} holds too many classes", d.bin_ids[b]));
                }
            }
        }
        Ok(self.objective(assign))
    }

    /// Objective in the original sense; exact on integral data.
    pub fn objective(&self, assign: &[u32]) -> f64 {
        let (n, m) = (self.n, self.m);
        let d = &self.data;
        let raw_cost = |i: usize, b: usize| -> f64 {
            if d.item_ptr.is_empty() {
                if d.dense_cost.is_empty() {
                    0.0
                } else {
                    d.dense_cost[i * m + b]
                }
            } else {
                let bins = &d.pair_bin[d.item_ptr[i]..d.item_ptr[i + 1]];
                let k = bins.binary_search(&b).expect("checked eligibility");
                d.pair_cost[d.item_ptr[i] + k]
            }
        };
        let mut open = vec![false; m];
        let mut terms: Vec<f64> = Vec::with_capacity(n + m);
        let (mut sa, mut sb) = (Vec::new(), Vec::new());
        for (i, &b) in assign.iter().enumerate() {
            if b == UNASSIGNED {
                terms.push(d.unassigned_cost.get(i).copied().unwrap_or(0.0));
                continue;
            }
            let b = b as usize;
            open[b] = true;
            terms.push(raw_cost(i, b));
            if self.product {
                sa.push(d.product_a[i * m + b]);
                sb.push(d.product_b[i * m + b]);
            }
        }
        for (b, &is_open) in open.iter().enumerate() {
            if is_open {
                terms.push(d.open_cost.get(b).copied().unwrap_or(0.0));
            }
        }
        let mut members: Vec<Vec<usize>> = Vec::new();
        if self.has_pairs() {
            members = vec![Vec::new(); m];
            for (i, &b) in assign.iter().enumerate() {
                if b != UNASSIGNED {
                    members[b as usize].push(i);
                }
            }
        }
        let raw_pair = |i: usize, j: usize| -> f64 { self.sign * self.pair(i, j) };
        if self.integral {
            let mut total: i128 = terms.iter().map(|&t| t as i128).sum();
            for bin in &members {
                for (a, &i) in bin.iter().enumerate() {
                    for &j in &bin[a + 1..] {
                        total += raw_pair(i, j) as i128;
                    }
                }
            }
            if self.product {
                let a: i128 = sa.iter().map(|&v| v as i128).sum();
                let b: i128 = sb.iter().map(|&v| v as i128).sum();
                total += a * b;
            }
            total as f64
        } else {
            let mut sum = Neumaier::default();
            for t in terms {
                sum.add(t);
            }
            for bin in &members {
                for (a, &i) in bin.iter().enumerate() {
                    for &j in &bin[a + 1..] {
                        sum.add(raw_pair(i, j));
                    }
                }
            }
            if self.product {
                let mut a = Neumaier::default();
                let mut b = Neumaier::default();
                sa.iter().for_each(|&v| a.add(v));
                sb.iter().for_each(|&v| b.add(v));
                sum.add(a.value() * b.value());
            }
            sum.value()
        }
    }

    /// True when the open-set search applies: uncapacitated, unconflicted,
    /// mandatory items, dense costs, linear objective.
    pub(crate) fn open_set_eligible(&self) -> bool {
        let d = &self.data;
        self.cost.is_some()
            && d.capacity.iter().all(|c| c.is_infinite())
            && d.min_load.iter().all(|&c| c == 0.0)
            && d.conflicts.is_empty()
            && d.classes.is_empty()
            && !self.has_pairs()
            && !self.product
            && (0..self.n).all(|i| !self.optional(i))
    }

    /// True when the objective only counts open bins at one equal cost.
    pub(crate) fn count_mode(&self) -> bool {
        let first = self.open_cost[0];
        first > 0.0
            && self.open_cost.iter().all(|&c| c == first)
            && self.elig_cost.iter().all(|&c| c == 0.0)
            && !self.has_pairs()
            && !self.product
            && (0..self.n).all(|i| !self.optional(i))
    }
}

#[derive(Clone, Debug)]
pub struct AssignmentLimits {
    pub time_limit_seconds: Option<f64>,
    pub max_work: u64,
    pub trace_limit: usize,
    pub cancellation: CancellationToken,
}

impl Default for AssignmentLimits {
    fn default() -> Self {
        Self {
            time_limit_seconds: Some(1.0),
            max_work: 2_000_000_000,
            trace_limit: 128,
            cancellation: CancellationToken::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignmentStopReason {
    Proved,
    /// The finite search ended without a proof or an exhausted limit.
    Completed,
    TimeLimit,
    WorkLimit,
    Cancelled,
}

impl AssignmentStopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proved => "proved",
            Self::Completed => "completed",
            Self::TimeLimit => "time_limit",
            Self::WorkLimit => "work_limit",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AssignmentDiagnostics {
    pub work: u64,
    pub iterations: u64,
    pub feasibility_steps: u64,
    pub weight_increases: u64,
    pub perturbations: u64,
    pub closed_bins: u64,
    pub open_set_swaps: u64,
    pub checked_candidates: u64,
    pub rejected_candidates: u64,
    pub resyncs: u64,
    pub drift_corrections: u64,
    pub mode: &'static str,
    pub lower_bound: Option<f64>,
    pub start_evaluated: bool,
    pub start_feasible: bool,
    pub start_violation: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssignmentImprovement {
    pub source: &'static str,
    pub objective: f64,
    pub work: u64,
    pub elapsed_seconds: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssignmentResult {
    pub model_id: String,
    /// Bin ID per item in item order, `None` for an unassigned item.
    pub assignment: Option<Vec<Option<u64>>>,
    pub objective: Option<f64>,
    pub first_solution_seconds: Option<f64>,
    pub elapsed_seconds: f64,
    pub stop_reason: AssignmentStopReason,
    pub trace: Vec<AssignmentImprovement>,
    pub diagnostics: AssignmentDiagnostics,
}

pub(crate) struct Budget<'a> {
    pub(crate) limits: &'a AssignmentLimits,
    start: Instant,
    pub(crate) work: u64,
    polls: u32,
    stopped: Option<AssignmentStopReason>,
}

impl<'a> Budget<'a> {
    fn new(limits: &'a AssignmentLimits) -> Self {
        Self {
            limits,
            start: Instant::now(),
            work: 0,
            polls: 0,
            stopped: None,
        }
    }

    pub(crate) fn elapsed(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    pub(crate) fn tick(&mut self, work: u64) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        self.work = self.work.saturating_add(work);
        if self.work >= self.limits.max_work {
            self.stopped = Some(AssignmentStopReason::WorkLimit);
            return false;
        }
        self.polls = self.polls.wrapping_add(1);
        if self.polls % 16 == 0 {
            if self.limits.cancellation.is_cancelled() {
                self.stopped = Some(AssignmentStopReason::Cancelled);
                return false;
            }
            if self
                .limits
                .time_limit_seconds
                .is_some_and(|t| self.elapsed() >= t)
            {
                self.stopped = Some(AssignmentStopReason::TimeLimit);
                return false;
            }
        }
        true
    }

    pub(crate) fn stopped(&self) -> Option<AssignmentStopReason> {
        self.stopped
    }

    pub(crate) fn stop(&mut self, reason: AssignmentStopReason) {
        self.stopped.get_or_insert(reason);
    }
}

pub(crate) struct Incumbent<'m> {
    model: &'m AssignmentModel,
    pub(crate) assign: Option<Vec<u32>>,
    pub(crate) value: f64,
    pub(crate) objective: f64,
    pub(crate) first: Option<f64>,
    pub(crate) trace: Vec<AssignmentImprovement>,
}

impl<'m> Incumbent<'m> {
    fn new(model: &'m AssignmentModel) -> Self {
        Self {
            model,
            assign: None,
            value: f64::INFINITY,
            objective: f64::NAN,
            first: None,
            trace: Vec::new(),
        }
    }

    pub(crate) fn offer(
        &mut self,
        assign: &[u32],
        source: &'static str,
        budget: &Budget<'_>,
        diagnostics: &mut AssignmentDiagnostics,
    ) -> bool {
        diagnostics.checked_candidates += 1;
        let objective = match self.model.check(assign) {
            Ok(objective) => objective,
            Err(_) => {
                diagnostics.rejected_candidates += 1;
                return false;
            }
        };
        let value = self.model.sign * objective;
        if self.assign.is_some() && value >= self.value {
            return false;
        }
        let elapsed = budget.elapsed();
        self.first.get_or_insert(elapsed);
        if self.trace.len() < budget.limits.trace_limit {
            self.trace.push(AssignmentImprovement {
                source,
                objective,
                work: budget.work,
                elapsed_seconds: elapsed,
            });
        }
        self.assign = Some(assign.to_vec());
        self.value = value;
        self.objective = objective;
        true
    }
}

/// Select a dedicated graph search for pure conflict graphs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssignmentMode {
    #[default]
    Auto,
    ColouringTabu,
    Colouring,
}

/// Search for a checked assignment. `start` gives a bin ID or `None` per
/// item; a feasible start is never lost, an infeasible one seeds the search.
pub fn solve_assignment(
    model: &AssignmentModel,
    start: Option<&[Option<u64>]>,
    limits: &AssignmentLimits,
    seed: u64,
) -> Result<AssignmentResult, AssignmentError> {
    solve_assignment_with_mode(model, start, limits, seed, AssignmentMode::Auto)
}

/// Search using an explicitly selected assignment mode.
pub fn solve_assignment_with_mode(
    model: &AssignmentModel,
    start: Option<&[Option<u64>]>,
    limits: &AssignmentLimits,
    seed: u64,
    mode: AssignmentMode,
) -> Result<AssignmentResult, AssignmentError> {
    let mode = if mode == AssignmentMode::Auto && model.implicit_colouring {
        AssignmentMode::Colouring
    } else {
        mode
    };
    let ineligibility = match mode {
        AssignmentMode::Auto => None,
        _ => model.data.colouring_ineligibility(),
    };
    if let Some(reason) = ineligibility {
        return Err(invalid(format!(
            "colouring requires a pure conflict graph: {reason}"
        )));
    }
    if limits
        .time_limit_seconds
        .is_some_and(|t| !t.is_finite() || t < 0.0)
    {
        return Err(invalid("time_limit_seconds must be finite and nonnegative"));
    }
    if limits.trace_limit > 4096 {
        return Err(invalid("trace_limit is at most 4096"));
    }
    let mut budget = Budget::new(limits);
    let mut diagnostics = AssignmentDiagnostics::default();
    let mut incumbent = Incumbent::new(model);
    let mut initial: Option<Vec<u32>> = None;
    if let Some(start) = start {
        diagnostics.start_evaluated = true;
        if start.len() != model.n {
            diagnostics.start_violation = Some("start must have one entry per item".into());
        } else {
            let position: std::collections::HashMap<u64, u32> = model
                .data
                .bin_ids
                .iter()
                .enumerate()
                .map(|(b, &id)| (id, b as u32))
                .collect();
            let assign: Option<Vec<u32>> = start
                .iter()
                .map(|entry| match entry {
                    None => Some(UNASSIGNED),
                    Some(id) => position.get(id).copied(),
                })
                .collect();
            match assign {
                None => diagnostics.start_violation = Some("start names an unknown bin".into()),
                Some(assign) => {
                    match model.check(&assign) {
                        Ok(_) => {
                            diagnostics.start_feasible = true;
                            incumbent.offer(&assign, "start", &budget, &mut diagnostics);
                        }
                        Err(reason) => diagnostics.start_violation = Some(reason),
                    }
                    initial = Some(assign);
                }
            }
        }
    }
    let mut random = Random::new(seed);
    if mode != AssignmentMode::Auto {
        let memetic = mode == AssignmentMode::Colouring;
        diagnostics.mode = if memetic {
            "colouring"
        } else {
            "colouring_tabu"
        };
        colouring::run(
            model,
            memetic,
            &mut budget,
            &mut random,
            &mut incumbent,
            &mut diagnostics,
        );
    } else if model.open_set_eligible() {
        diagnostics.mode = "open_set";
        open_set::run(
            model,
            initial.as_deref(),
            &mut budget,
            &mut random,
            &mut incumbent,
            &mut diagnostics,
        );
    } else {
        diagnostics.mode = if model.count_mode() {
            "bin_count"
        } else {
            "general"
        };
        search::run(
            model,
            initial,
            &mut budget,
            &mut random,
            &mut incumbent,
            &mut diagnostics,
        );
    }
    diagnostics.work = budget.work;
    // A checked colouring and a matching certified bound already prove the
    // optimum, even if the next construction step hit its work or time cap.
    let stop_reason = if mode != AssignmentMode::Auto
        && incumbent.assign.is_some()
        && diagnostics.lower_bound == Some(incumbent.objective)
        && budget.stopped() != Some(AssignmentStopReason::Cancelled)
    {
        AssignmentStopReason::Proved
    } else {
        budget.stopped().unwrap_or(AssignmentStopReason::Completed)
    };
    let assignment = incumbent.assign.as_ref().map(|assign| {
        assign
            .iter()
            .map(|&b| (b != UNASSIGNED).then(|| model.data.bin_ids[b as usize]))
            .collect()
    });
    Ok(AssignmentResult {
        model_id: model.data.model_id.clone(),
        objective: assignment.as_ref().map(|_| incumbent.objective),
        assignment,
        first_solution_seconds: incumbent.first,
        elapsed_seconds: budget.elapsed(),
        stop_reason,
        trace: incumbent.trace,
        diagnostics,
    })
}

#[cfg(test)]
mod tests;
