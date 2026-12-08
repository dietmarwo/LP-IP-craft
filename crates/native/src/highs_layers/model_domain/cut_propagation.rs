//! Serial cut-pool propagation from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::{BoundSide, DomainReason, ModelDomain, row_activity, row_propagation};
use crate::highs_layers::LayerCut;

#[derive(Clone, Debug)]
pub(super) struct PropagatedCut {
    pub(super) cut: LayerCut,
    threshold: f64,
    marked: bool,
}

pub(super) struct Checkpoint {
    cuts: Vec<(usize, f64, bool)>,
    queue: Vec<usize>,
}

impl ModelDomain {
    pub fn admit_propagated_cut(&mut self, id: usize, cut: LayerCut) {
        if self.cuts.len() <= id {
            self.cuts.resize_with(id + 1, || None);
        }
        if self.cuts.get(id).is_some_and(Option::is_some) {
            self.remove_propagated_cut(id);
        }
        if self.cut_incidence.is_empty() {
            self.cut_incidence.resize_with(self.columns.len(), Vec::new);
        }
        for &(j, a) in &cut.entries {
            self.cut_incidence[j].push((id, a));
        }
        let threshold = self.cut_threshold(&cut);
        self.cuts[id] = Some(PropagatedCut {
            cut,
            threshold,
            marked: false,
        });
        self.mark_cut(id, false);
    }

    pub fn retain_propagated_cuts(&mut self, contains: impl Fn(usize) -> bool) {
        for id in 0..self.cuts.len() {
            if self.cuts[id].is_some() && !contains(id) {
                self.remove_propagated_cut(id);
            }
        }
    }

    fn remove_propagated_cut(&mut self, id: usize) {
        if let Some(entry) = self.cuts[id].take() {
            for (j, _) in entry.cut.entries {
                self.cut_incidence[j].retain(|&(i, _)| i != id);
            }
            self.cut_queue.retain(|&i| i != id);
        }
    }

    fn cut_threshold(&self, cut: &LayerCut) -> f64 {
        cut.entries
            .iter()
            .map(|&(j, a)| self.threshold_of(j, a))
            .fold(-self.options.feasibility, f64::max)
    }

    fn mark_cut(&mut self, id: usize, detect_conflict: bool) {
        let entry = self.cuts[id].as_mut().expect("linked cut");
        let (activity, infinite) = row_activity(&self.columns, &entry.cut.entries, true);
        if detect_conflict
            && infinite == 0
            && activity.value() - entry.cut.rhs > self.options.feasibility
        {
            self.conflict = Some(DomainReason::Cut(id));
        } else if !entry.marked
            && (infinite == 1 || entry.cut.rhs - activity.value() <= entry.threshold)
        {
            entry.marked = true;
            self.cut_queue.push(id);
        }
    }

    pub(super) fn update_cut_activity(&mut self, column: usize, lower: bool) {
        let Some(incidence) = self.cut_incidence.get(column) else {
            return;
        };
        for index in (0..incidence.len()).rev() {
            let (id, a) = self.cut_incidence[column][index];
            if (a > 0.) == lower {
                self.mark_cut(id, true);
                if self.conflict.is_some() {
                    break;
                }
            }
        }
    }

    pub(super) fn propagate_cut_rows(&mut self) {
        let pending = std::mem::take(&mut self.cut_queue);
        let mut updates = Vec::new();
        for id in pending {
            let entry = self.cuts[id].as_ref().expect("queued cut");
            let result = row_propagation(
                &self.columns,
                &entry.cut.entries,
                entry.cut.rhs,
                BoundSide::Upper,
                self.options,
            );
            updates.extend(result.changes.into_iter().map(|change| (id, change)));
            let threshold = self.cut_threshold(&entry.cut);
            let entry = self.cuts[id].as_mut().expect("queued cut");
            entry.threshold = threshold;
            entry.marked = false;
        }
        for (id, change) in updates {
            self.change_bound(change, DomainReason::Cut(id));
            if self.conflict.is_some() {
                break;
            }
        }
    }

    /// Probes change bounds temporarily and may consume queued cuts.
    pub(super) fn cut_propagation_checkpoint(&self) -> Checkpoint {
        Checkpoint {
            cuts: self
                .cuts
                .iter()
                .enumerate()
                .filter_map(|(i, entry)| {
                    let cut = entry.as_ref()?;
                    Some((i, cut.threshold, cut.marked))
                })
                .collect(),
            queue: self.cut_queue.clone(),
        }
    }

    pub(super) fn restore_cut_propagation(&mut self, checkpoint: Checkpoint) {
        for (id, threshold, marked) in checkpoint.cuts {
            let cut = self.cuts[id].as_mut().expect("existing cut");
            cut.threshold = threshold;
            cut.marked = marked;
        }
        self.cut_queue = checkpoint.queue;
    }
}
