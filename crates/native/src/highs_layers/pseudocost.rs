// Serial HighsPseudocost updates and scores from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::BoundSide;

const MIN: f64 = 1e-6;

#[derive(Clone, Copy, Debug, Default)]
struct Average {
    value: f64,
    count: usize,
}

impl Average {
    fn add(&mut self, value: f64) {
        let difference = value - self.value;
        self.count += 1;
        self.value += difference / self.count as f64;
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Direction {
    cost: Average,
    inferences: Average,
    cutoffs: usize,
    conflict: f64,
}

#[derive(Clone, Debug)]
pub struct SerialPseudocost {
    columns: Vec<[Direction; 2]>,
    cost: Average,
    inferences: Average,
    cutoffs: usize,
    conflict_total: f64,
    conflict_weight: f64,
    minimum_observations: usize,
    degeneracy: f64,
}

impl SerialPseudocost {
    pub fn new(columns: usize, minimum_observations: usize) -> Self {
        Self {
            columns: vec![[Direction::default(); 2]; columns],
            cost: Average::default(),
            inferences: Average::default(),
            cutoffs: 0,
            conflict_total: 0.,
            conflict_weight: 1.,
            minimum_observations,
            degeneracy: 1.,
        }
    }

    pub fn set_degeneracy(&mut self, factor: f64) {
        assert!(factor >= 1.);
        self.degeneracy = factor;
    }

    pub fn set_minimum_observations(&mut self, count: usize) {
        self.minimum_observations = count;
    }

    pub fn observe_gain(&mut self, column: usize, change: f64, gain: f64) {
        assert!(change != 0. && gain >= 0.);
        let index = usize::from(change < 0.);
        let unit = if index == 0 {
            gain / change
        } else {
            -gain / change
        };
        self.columns[column][index].cost.add(unit);
        self.cost.add(unit);
    }

    pub fn observe_inferences(&mut self, column: usize, side: BoundSide, count: usize) {
        self.inferences.add(count as f64);
        self.columns[column][index(side)]
            .inferences
            .add(count as f64);
    }

    pub fn observe_cutoff(&mut self, column: usize, side: BoundSide) {
        self.cutoffs += 1;
        self.columns[column][index(side)].cutoffs += 1;
    }

    pub fn observe_conflict(&mut self, column: usize, side: BoundSide) {
        self.columns[column][index(side)].conflict += self.conflict_weight;
        self.conflict_total += self.conflict_weight;
    }

    pub fn age_conflicts(&mut self) {
        self.conflict_weight *= 1.02;
        if self.conflict_weight > 1000. {
            let factor = 1. / self.conflict_weight;
            self.conflict_weight = 1.;
            self.conflict_total *= factor;
            for direction in self.columns.iter_mut().flatten() {
                direction.conflict *= factor;
            }
        }
    }

    pub fn average_cost(&self) -> f64 {
        self.cost.value
    }

    pub fn observations(&self, column: usize) -> [usize; 2] {
        self.columns[column].map(|direction| direction.cost.count)
    }

    pub fn reliable(&self, column: usize) -> [bool; 2] {
        self.observations(column)
            .map(|count| count >= self.minimum_observations)
    }

    pub fn inferences(&self, column: usize) -> [f64; 2] {
        self.columns[column].map(|direction| direction.inferences.value)
    }

    /// Scores are in up, down order. The offset form blends sparse samples
    /// with the global mean, as in the original child-selection rules.
    pub fn predicted_gain(&self, column: usize, point: f64, offset: Option<f64>) -> [f64; 2] {
        let [up, down] = self.columns[column];
        let expected = |direction: Direction, distance: f64| {
            let count = direction.cost.count;
            let local = direction.cost.value;
            let average = self.cost.value;
            if let Some(offset) = offset {
                let cost = if count == 0 || count < self.minimum_observations {
                    let weight = if count == 0 {
                        0.
                    } else {
                        0.9 + 0.1 * count as f64 / self.minimum_observations as f64
                    };
                    weight * local + (1. - weight) * average
                } else {
                    local
                };
                distance * (offset + cost)
            } else {
                distance * if count == 0 { average } else { local }
            }
        };
        [
            expected(up, point.ceil() - point),
            expected(down, point - point.floor()),
        ]
    }

    pub fn score(&self, column: usize, [up, down]: [f64; 2]) -> f64 {
        let directions = self.columns[column];
        let infer = directions.map(|direction| direction.inferences.value);
        let cutoff = directions.map(cutoff_fraction);
        let conflict = directions.map(|direction| direction.conflict / self.conflict_weight);
        let avg_cutoff =
            self.cutoffs as f64 / (self.cutoffs as f64 + self.cost.count as f64).max(1.);
        let avg_conflict = self.conflict_total / (self.conflict_weight * self.columns.len() as f64);
        let cost_score = combined([up, down], self.cost.value);
        let inference_score = combined(infer, self.inferences.value);
        let cutoff_score = combined(cutoff, avg_cutoff);
        let conflict_score = combined(conflict, avg_conflict);
        map_score(cost_score) / self.degeneracy
            + self.degeneracy
                * (1e-2 * map_score(conflict_score)
                    + 1e-4 * (map_score(cutoff_score) + map_score(inference_score)))
    }

    pub fn directional_scores(&self, column: usize, point: f64) -> [f64; 2] {
        let gains = self.predicted_gain(column, point, None);
        let avg_cutoff =
            self.cutoffs as f64 / (self.cutoffs as f64 + self.cost.count as f64).max(1.);
        let avg_conflict = self.conflict_total / (self.conflict_weight * self.columns.len() as f64);
        std::array::from_fn(|i| {
            let direction = self.columns[column][i];
            let cost = gains[i] / self.cost.value.max(MIN);
            let inference = direction.inferences.value / self.inferences.value.max(MIN);
            let cutoff = cutoff_fraction(direction) / avg_cutoff.max(MIN);
            let conflict = (direction.conflict / self.conflict_weight) / avg_conflict.max(MIN);
            map_score(cost)
                + (1e-2 * map_score(conflict) + 1e-4 * (map_score(cutoff) + map_score(inference)))
        })
    }
}

fn index(side: BoundSide) -> usize {
    usize::from(side == BoundSide::Upper)
}

fn combined([a, b]: [f64; 2], average: f64) -> f64 {
    a.max(MIN) * b.max(MIN) / (average * average).max(MIN)
}

fn cutoff_fraction(direction: Direction) -> f64 {
    direction.cutoffs as f64 / (direction.cutoffs as f64 + direction.cost.count as f64).max(1.)
}

fn map_score(score: f64) -> f64 {
    1. - 1. / (1. + score)
}
