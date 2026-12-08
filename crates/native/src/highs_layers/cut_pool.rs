//! Serial cut admission, scoring, filtering, and lifetime from HiGHS HighsCutPool.
use super::compensated::Compensated;
use super::domain::DomainBox;
use super::highs_hash::{normalized_hash, tie_hash};

#[derive(Clone, Debug)]
pub struct LayerCut {
    pub entries: Vec<(usize, f64)>,
    pub rhs: f64,
}

#[derive(Debug)]
struct Entry {
    cut: LayerCut,
    integral: bool,
    normalization: f64,
    age: Option<usize>,
    signature: Vec<(usize, (i16, i16))>,
}

#[derive(Debug)]
pub struct SerialCutPool {
    entries: Vec<Option<Entry>>,
    free: Vec<usize>,
    age_limit: usize,
    soft_limit: usize,
    best_score: f64,
    min_score_factor: f64,
}

impl SerialCutPool {
    pub fn new(age_limit: usize, soft_limit: usize) -> Self {
        Self {
            entries: Vec::new(),
            free: Vec::new(),
            age_limit,
            soft_limit,
            best_score: 0.,
            min_score_factor: 0.9,
        }
    }

    pub fn insert(&mut self, cut: LayerCut) -> Option<usize> {
        self.insert_with_integrality(cut, false)
    }

    pub fn insert_with_integrality(&mut self, mut cut: LayerCut, integral: bool) -> Option<usize> {
        let norm: f64 = cut.entries.iter().map(|&(_, a)| a * a).sum();
        if norm <= 0. || !norm.is_finite() || !cut.rhs.is_finite() {
            return None;
        }
        let largest = cut.entries.iter().map(|&(_, a)| a.abs()).fold(0., f64::max);
        let normalization = 1. / norm.sqrt();
        let scale = 1. / largest;
        cut.entries.sort_unstable_by_key(|&(j, _)| j);
        let signature: Vec<_> = cut
            .entries
            .iter()
            .map(|&(j, a)| (j, normalized_hash(a * scale)))
            .collect();
        let entry = Entry {
            cut,
            integral,
            normalization,
            age: Some(self.age_limit.saturating_sub(5)),
            signature,
        };
        for old in self.entries.iter().flatten() {
            if entry.signature == old.signature && parallelism(old, &entry) >= 1. - 1e-6 {
                return None;
            }
        }
        let id = if let Some(id) = self.free.pop() {
            self.entries[id] = Some(entry);
            id
        } else {
            self.entries.push(Some(entry));
            self.entries.len() - 1
        };
        Some(id)
    }

    pub fn cut(&self, id: usize) -> Option<&LayerCut> {
        self.entries.get(id)?.as_ref().map(|entry| &entry.cut)
    }

    pub(super) fn integral(&self, id: usize) -> bool {
        self.entries[id].as_ref().expect("LP cut").integral
    }

    pub fn counts(&self) -> (usize, usize) {
        let total = self.entries.len() - self.free.len();
        let available = self
            .entries
            .iter()
            .flatten()
            .filter(|entry| entry.age.is_some())
            .count();
        (total, available)
    }

    fn effective_age_limit(&self, minimum: usize) -> usize {
        let mut limit = self.age_limit;
        let mut available = self.counts().1;
        while limit > minimum && available > self.soft_limit {
            available -= self
                .entries
                .iter()
                .flatten()
                .filter(|e| e.age == Some(limit))
                .count();
            limit -= 1;
        }
        limit
    }

    pub fn release(&mut self, id: usize) {
        if let Some(entry) = &mut self.entries[id] {
            entry.age = Some(1);
        }
    }

    pub fn age(&mut self) {
        let limit = self.effective_age_limit(5);
        for (id, slot) in self.entries.iter_mut().enumerate() {
            let Some(age) = slot.as_mut().and_then(|entry| entry.age.as_mut()) else {
                continue;
            };
            *age += 1;
            if *age > limit {
                *slot = None;
                self.free.push(id);
            }
        }
    }

    pub fn separate(&mut self, point: &[f64], columns: &[DomainBox], tolerance: f64) -> Vec<usize> {
        let limit = self.effective_age_limit(1);
        let mut candidates = Vec::new();
        for (id, slot) in self.entries.iter_mut().enumerate() {
            let Some(entry) = slot else { continue };
            let Some(age) = entry.age.as_mut() else {
                continue;
            };
            let cut = &entry.cut;
            let violation = cut
                .entries
                .iter()
                .fold(-cut.rhs, |sum, &(j, a)| sum + a * point[j]);
            if violation <= tolerance {
                *age += 1;
                if *age >= limit {
                    *slot = None;
                    self.free.push(id);
                }
                continue;
            }
            *age = 0;
            let mut norm = Compensated::new(0.);
            let mut active = 0;
            for &(j, a) in &cut.entries {
                let contributes = if a > 0. {
                    point[j] > columns[j].lower + tolerance
                } else {
                    point[j] < columns[j].upper - tolerance
                };
                if contributes {
                    norm.add(a * a);
                    active += 1;
                }
            }
            candidates.push((id, violation / (active as f64 * norm.value().sqrt())));
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        let count = candidates.len();
        candidates.sort_unstable_by(|&(id1, a), &(id2, b)| {
            b.total_cmp(&a)
                .then_with(|| (tie_hash(id2, count), id2).cmp(&(tie_hash(id1, count), id1)))
        });
        self.best_score = self.best_score.max(candidates[0].1);
        let score = self.min_score_factor * self.best_score;
        let mut n = candidates.partition_point(|&(_, value)| value >= score);
        if n <= count / 20 {
            n = (count / 2).max(1);
            self.min_score_factor = candidates[n - 1].1 / self.best_score;
        } else if n == count {
            self.min_score_factor = candidates[count - 1].1 / self.best_score;
        }
        let mut selected = Vec::new();
        for &(candidate, _) in &candidates[..n] {
            let row = self.entries[candidate].as_ref().unwrap();
            let parallel = selected.iter().any(|&prior: &usize| {
                parallelism(self.entries[prior].as_ref().unwrap(), row) > 0.1
            });
            if !parallel {
                self.entries[candidate].as_mut().unwrap().age = None;
                selected.push(candidate);
            }
        }
        selected
    }
}

fn parallelism(a: &Entry, b: &Entry) -> f64 {
    let mut values = b.cut.entries.iter().peekable();
    let mut dot = 0.;
    for &(column, coefficient) in &a.cut.entries {
        while values.peek().is_some_and(|&&(j, _)| j < column) {
            values.next();
        }
        if let Some(&&(j, v)) = values.peek() {
            if j == column {
                dot += coefficient * v;
            }
        }
    }
    dot * a.normalization * b.normalization
}
