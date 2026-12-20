//! Bounded dynamic programming for one item in a complete binary demand tree.
//!
//! The caller fixes the orders of the other items and supplies their residual
//! capacities, pathwise commitments and marginal regular-order prices. The
//! input incumbent quantities determine the order of enumeration.

use std::{
    collections::HashMap,
    fmt,
    time::{Duration, Instant},
};

pub const SETTINGS_LEN: usize = 12;
pub const NODE_ROW_LEN: usize = 10;
pub const MAX_LOTS: usize = 8;
pub const MAX_DAYS: usize = 10;
pub const MAX_CONFIG_LEN: usize = ((1 << MAX_DAYS) - 1) * NODE_ROW_LEN;
pub const MAX_PRICES_LEN: usize = ((1 << MAX_DAYS) - 1) * 256;

const MAX_STATES: usize = 850_000;
const MAX_MILLISECONDS: usize = 2_750;
const MAX_QUANTITY: usize = 255;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidInput(&'static str),
    Overflow,
    Reconstruction,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => f.write_str(message),
            Self::Overflow => f.write_str("perishable item DP cost range exceeded"),
            Self::Reconstruction => f.write_str("perishable item DP policy reconstruction failed"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Stop {
    Complete = 0,
    StateLimit = 1,
    TimeLimit = 2,
    Infeasible = 3,
}

#[derive(Debug)]
pub struct Outcome {
    pub stop: Stop,
    pub cost: Option<i64>,
    pub states: usize,
    pub orders: Vec<i64>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct State {
    lots: u64,
    pending: u64,
    used_express_days: u8,
}

#[derive(Clone, Copy)]
struct Decision {
    cost: i64,
    regular: u8,
    express: u8,
}

impl Decision {
    const INFEASIBLE: Self = Self {
        cost: i64::MAX,
        regular: 0,
        express: 0,
    };

    fn feasible(self) -> bool {
        self.cost != Self::INFEASIBLE.cost
    }
}

struct Node<'a> {
    weight: i64,
    cold: usize,
    demand: [u64; 2],
    regular_cost: &'a [i64],
    express_cap: usize,
    other_express: bool,
    other_future_express: usize,
    original_regular: usize,
    original_express: usize,
}

struct Settings {
    duration: Duration,
    state_limit: usize,
    life: usize,
    lead: usize,
    pack: usize,
    regular_minimum: usize,
    express_days: usize,
    express_price: i64,
    express_fee: i64,
    lost: i64,
    hold: i64,
    expire: i64,
}

struct Solver<'a> {
    settings: Settings,
    nodes: Vec<Node<'a>>,
    memo: Vec<HashMap<State, Decision>>,
    started: Instant,
    states: usize,
    choices: usize,
    root_best: Decision,
}

fn bounded(value: i64, min: usize, max: usize, field: &'static str) -> Result<usize, Error> {
    match usize::try_from(value) {
        Ok(value) if (min..=max).contains(&value) => Ok(value),
        _ => Err(Error::InvalidInput(field)),
    }
}

fn sum_lots(mut lots: u64) -> usize {
    let mut total = 0;
    while lots != 0 {
        total += (lots & 255) as usize;
        lots >>= 8;
    }
    total
}

fn ordered_quantities(original: usize, limit: usize) -> impl Iterator<Item = usize> {
    (original <= limit)
        .then_some(original)
        .into_iter()
        .chain((0..=limit).filter(move |&quantity| quantity != original))
}

fn sell(mut lots: u64, mut shortage: u64) -> (u64, u64) {
    let mut shift = 0;
    while (lots >> shift) != 0 {
        let sold = ((lots >> shift) & 255).min(shortage);
        lots -= sold << shift;
        shortage -= sold;
        if shortage == 0 || shift == 56 {
            break;
        }
        shift += 8;
    }
    (lots, shortage)
}

impl Settings {
    fn parse(settings: &[i64], days: usize) -> Result<Self, Error> {
        let &[
            milliseconds,
            state_limit,
            life,
            lead,
            pack,
            minimum,
            express_days,
            express_price,
            express_fee,
            lost,
            hold,
            expire,
        ] = settings
        else {
            return Err(Error::InvalidInput("item DP needs 12 settings"));
        };
        let milliseconds = bounded(
            milliseconds,
            0,
            MAX_MILLISECONDS,
            "item DP milliseconds must be between 0 and 2750",
        )?;
        Ok(Self {
            duration: Duration::from_millis(milliseconds as u64),
            state_limit: bounded(
                state_limit,
                0,
                MAX_STATES,
                "item DP state limit must be between 0 and 850000",
            )?,
            life: bounded(life, 1, MAX_LOTS, "shelf life must be between 1 and 8")?,
            lead: bounded(
                lead,
                1,
                MAX_DAYS.min(MAX_LOTS),
                "lead must be between 1 and 8",
            )?,
            pack: bounded(pack, 1, MAX_QUANTITY, "pack must be between 1 and 255")?,
            regular_minimum: bounded(
                minimum,
                0,
                MAX_QUANTITY,
                "regular minimum must be between 0 and 255",
            )?,
            express_days: bounded(express_days, 0, days, "express-day quota exceeds horizon")?,
            express_price,
            express_fee,
            lost,
            hold,
            expire,
        })
    }

    fn prepare_nodes<'a>(
        &self,
        config: &[i64],
        prices: &'a [i64],
        days: usize,
    ) -> Result<Vec<Node<'a>>, Error> {
        let count = config.len() / NODE_ROW_LEN;
        let mut nodes = Vec::with_capacity(count);
        let mut remaining_prices = prices;
        let mut bound = 0;
        for (index, row) in config.chunks_exact(NODE_ROW_LEN).enumerate() {
            let day = (index + 1).ilog2() as usize;
            let weight = 1 << (days - day);
            if row[0] != weight {
                return Err(Error::InvalidInput("incorrect item DP node weight"));
            }
            let regular_cap = bounded(
                row[4],
                0,
                if day + self.lead < days {
                    MAX_QUANTITY
                } else {
                    0
                },
                "regular cap out of range or order arrives outside horizon",
            )?;
            let (regular_cost, rest) = remaining_prices
                .split_at_checked(regular_cap + 1)
                .ok_or(Error::InvalidInput("too few item DP prices"))?;
            remaining_prices = rest;
            let node = Node {
                weight,
                cold: bounded(
                    row[1],
                    0,
                    MAX_QUANTITY,
                    "cold cap must be between 0 and 255",
                )?,
                demand: [
                    u64::try_from(row[2]).map_err(|_| Error::InvalidInput("negative demand"))?,
                    u64::try_from(row[3]).map_err(|_| Error::InvalidInput("negative demand"))?,
                ],
                regular_cost,
                express_cap: bounded(
                    row[5],
                    0,
                    MAX_QUANTITY,
                    "express cap must be between 0 and 255",
                )?,
                other_express: bounded(row[6], 0, 1, "other express flag must be 0 or 1")? != 0,
                other_future_express: bounded(
                    row[7],
                    0,
                    days - day - 1,
                    "future express commitments exceed remaining horizon",
                )?,
                original_regular: bounded(row[8], 0, regular_cap, "original regular exceeds cap")?,
                original_express: bounded(
                    row[9],
                    0,
                    MAX_QUANTITY,
                    "original express out of range",
                )?,
            };
            if node.original_express > node.express_cap {
                return Err(Error::InvalidInput("original express exceeds cap"));
            }
            // Every partial or full policy cost is bounded by the sum of
            // node contributions. This also reserves i64::MAX for infeasibility.
            let node_bound = self.node_cost_bound(&node);
            if node_bound > (i64::MAX as u128 - 1 - bound) / weight as u128 {
                return Err(Error::Overflow);
            }
            bound += weight as u128 * node_bound;
            nodes.push(node);
        }
        if !remaining_prices.is_empty() {
            return Err(Error::InvalidInput("too many item DP prices"));
        }
        for (index, node) in nodes.iter().enumerate().take(count / 2) {
            let child_count =
                |i: usize| nodes[i].other_future_express + usize::from(nodes[i].other_express);
            let child = 2 * index + 1;
            if node.other_future_express != child_count(child).max(child_count(child + 1)) {
                return Err(Error::InvalidInput(
                    "inconsistent future express commitments",
                ));
            }
        }
        Ok(nodes)
    }

    fn node_cost_bound(&self, node: &Node<'_>) -> u128 {
        let magnitude = |cost: i64| u128::from(cost.unsigned_abs());
        let express_fee = if node.express_cap > 0 && !node.other_express {
            magnitude(self.express_fee)
        } else {
            0
        };
        node.regular_cost
            .iter()
            .copied()
            .map(magnitude)
            .max()
            .unwrap_or(0)
            + node.express_cap as u128 * magnitude(self.express_price)
            + express_fee
            + u128::from(node.demand[0].max(node.demand[1])) * magnitude(self.lost)
            + node.cold as u128 * (magnitude(self.hold) + 2 * magnitude(self.expire))
    }

    fn available(&self, state: State, express: usize) -> u64 {
        // The residual cold cap limits all lots including new receipts to
        // one byte each. Aging always clears the highest byte before entry.
        let fresh = (express + (state.pending & 255) as usize) * self.pack;
        state.lots + ((fresh as u64) << (8 * (self.life - 1)))
    }

    fn pending(&self, state: State, regular: usize) -> u64 {
        (state.pending >> 8) | ((regular as u64) << (8 * (self.lead - 1)))
    }
}

impl Solver<'_> {
    fn expired(&self) -> bool {
        self.started.elapsed() >= self.settings.duration
    }

    fn search(&mut self, index: usize, state: State) -> Result<Decision, Stop> {
        if let Some(&decision) = self.memo[index].get(&state) {
            return Ok(decision);
        }
        if self.states == self.settings.state_limit {
            return Err(Stop::StateLimit);
        }
        self.states += 1;

        let settings = &self.settings;
        let node = &self.nodes[index];
        let incoming = sum_lots(state.lots) + (state.pending & 255) as usize * settings.pack;
        let used = usize::from(state.used_express_days);
        let committed = used + node.other_future_express + usize::from(node.other_express);
        if incoming > node.cold || committed > settings.express_days {
            self.memo[index].insert(state, Decision::INFEASIBLE);
            return Ok(Decision::INFEASIBLE);
        }

        let express_cap = if !node.other_express && committed == settings.express_days {
            0
        } else {
            node.express_cap.min((node.cold - incoming) / settings.pack)
        };
        let regular_cap = node.regular_cost.len() - 1;
        let child = 2 * index + 1;
        let terminal = child >= self.nodes.len();
        let mut best = Decision::INFEASIBLE;

        for express in ordered_quantities(node.original_express, express_cap) {
            let settings = &self.settings;
            let node = &self.nodes[index];
            let express_cost = express as i64 * settings.express_price
                + if express > 0 && !node.other_express {
                    settings.express_fee
                } else {
                    0
                };
            let stock = settings.available(state, express);
            let next_used = state.used_express_days + u8::from(node.other_express || express > 0);
            let mut next_lots = [0; 2];
            let mut edge_cost = 0;
            for (branch, demand) in node.demand.into_iter().enumerate() {
                let (after_sales, shortage) = sell(stock, demand);
                next_lots[branch] = after_sales >> 8;
                let remaining = sum_lots(next_lots[branch]) as i64;
                edge_cost += shortage as i64 * settings.lost
                    + (after_sales & 255) as i64 * settings.expire
                    + remaining * settings.hold
                    + if terminal {
                        remaining * settings.expire
                    } else {
                        0
                    };
            }
            // Weight is at least two, so the prevalidated weighted bound
            // also covers the unweighted sum of both edges.
            let base_cost = node.weight * express_cost + node.weight / 2 * edge_cost;

            for regular in ordered_quantities(node.original_regular, regular_cap) {
                self.choices += 1;
                if self.choices & 1023 == 1 && self.expired() {
                    return Err(Stop::TimeLimit);
                }
                if regular != 0 && regular < self.settings.regular_minimum {
                    continue;
                }
                let node = &self.nodes[index];
                let mut cost = base_cost + node.weight * node.regular_cost[regular];
                if !terminal {
                    let pending = self.settings.pending(state, regular);
                    for (branch, lots) in next_lots.into_iter().enumerate() {
                        let child_state = State {
                            lots,
                            pending,
                            used_express_days: next_used,
                        };
                        let decision = self.search(child + branch, child_state)?;
                        if !decision.feasible() {
                            cost = Decision::INFEASIBLE.cost;
                            break;
                        }
                        cost += decision.cost;
                    }
                }
                if cost < best.cost {
                    best = Decision {
                        cost,
                        regular: regular as u8,
                        express: express as u8,
                    };
                    if index == 0 {
                        self.root_best = best;
                    }
                }
            }
        }
        self.memo[index].insert(state, best);
        Ok(best)
    }

    fn reconstruct(
        &self,
        index: usize,
        state: State,
        decision: Decision,
        orders: &mut [i64],
    ) -> Result<(), Error> {
        orders[2 * index] = i64::from(decision.regular);
        orders[2 * index + 1] = i64::from(decision.express);
        let child = 2 * index + 1;
        if child >= self.nodes.len() {
            return Ok(());
        }

        let node = &self.nodes[index];
        let stock = self
            .settings
            .available(state, usize::from(decision.express));
        let pending = self.settings.pending(state, usize::from(decision.regular));
        let used_express_days =
            state.used_express_days + u8::from(node.other_express || decision.express > 0);
        for (branch, demand) in node.demand.into_iter().enumerate() {
            let (after_sales, _) = sell(stock, demand);
            let child_state = State {
                lots: after_sales >> 8,
                pending,
                used_express_days,
            };
            let decision = self.memo[child + branch]
                .get(&child_state)
                .ok_or(Error::Reconstruction)?;
            self.reconstruct(child + branch, child_state, *decision, orders)?;
        }
        Ok(())
    }
}

/// Solve a bounded single-item search. Settings are (milliseconds, states,
/// shelf life, lead, pack size, regular minimum, express days, express price,
/// express fee, lost-sale cost, holding cost, expiration cost).
///
/// Each breadth-first node row has (weight, residual cold cap in units, two
/// demands, regular cap, express cap, other express flag, maximum fixed express
/// days below the node, original regular and express quantities). The weight
/// is the number of leaves below the node. Prices are concatenated regular
/// price rows indexed from zero to the node's regular cap, inclusive. Initial
/// lots are listed from earliest to latest expiry.
///
/// A complete or interrupted search can return a feasible policy, interleaved
/// regular/express per node. An infeasible search or a limit reached before any
/// complete policy returns no cost and no orders.
pub fn solve(
    settings: &[i64],
    config: &[i64],
    prices: &[i64],
    initial: &[i64],
) -> Result<Outcome, Error> {
    let started = Instant::now();
    if config.is_empty()
        || config.len() > MAX_CONFIG_LEN
        || config.len() % NODE_ROW_LEN != 0
        || prices.len() > MAX_PRICES_LEN
    {
        return Err(Error::InvalidInput(
            "invalid item DP config or price array length",
        ));
    }
    let count = config.len() / NODE_ROW_LEN;
    if !(count + 1).is_power_of_two() {
        return Err(Error::InvalidInput("item DP needs a complete binary tree"));
    }
    let settings = Settings::parse(settings, (count + 1).ilog2() as usize)?;
    if initial.len() != settings.life {
        return Err(Error::InvalidInput(
            "initial lot count must equal shelf life",
        ));
    }
    let mut lots = 0;
    for (age, &quantity) in initial.iter().enumerate() {
        let quantity = bounded(
            quantity,
            0,
            MAX_QUANTITY,
            "initial lots must be between 0 and 255",
        )?;
        lots |= (quantity as u64) << (8 * age);
    }
    let nodes = settings.prepare_nodes(config, prices, (count + 1).ilog2() as usize)?;
    let root = State {
        lots,
        pending: 0,
        used_express_days: 0,
    };
    let mut solver = Solver {
        settings,
        nodes,
        memo: (0..count).map(|_| HashMap::new()).collect(),
        started,
        states: 0,
        choices: 0,
        root_best: Decision::INFEASIBLE,
    };
    let (stop, decision) = if solver.expired() {
        (Stop::TimeLimit, solver.root_best)
    } else {
        match solver.search(0, root) {
            Ok(decision) if !decision.feasible() => (Stop::Infeasible, decision),
            Ok(decision) if solver.expired() => (Stop::TimeLimit, decision),
            Ok(decision) => (Stop::Complete, decision),
            Err(stop) => (stop, solver.root_best),
        }
    };
    let mut orders = Vec::new();
    let cost = if decision.feasible() {
        orders.resize(2 * count, 0);
        solver.reconstruct(0, root, decision, &mut orders)?;
        Some(decision.cost)
    } else {
        None
    };
    Ok(Outcome {
        stop,
        cost,
        states: solver.states,
        orders,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_DAY_SETTINGS: [i64; SETTINGS_LEN] = [1_000, 100, 1, 1, 1, 1, 0, 2, 3, 10, 0, 0];
    const REGULAR_CONFIG: [i64; 3 * NODE_ROW_LEN] = [
        4, 2, 0, 0, 1, 0, 0, 0, 0, 0, // root
        2, 2, 1, 1, 0, 0, 0, 0, 0, 0, // left
        2, 2, 1, 1, 0, 0, 0, 0, 0, 0, // right
    ];

    #[test]
    fn receipt_and_state_limit_preserve_the_best_complete_policy() {
        let prices = [0, 2, 0, 0];
        let result = solve(&TWO_DAY_SETTINGS, &REGULAR_CONFIG, &prices, &[0]).unwrap();
        assert_eq!(result.stop, Stop::Complete);
        assert_eq!(result.cost, Some(8));
        assert_eq!(result.orders, [1, 0, 0, 0, 0, 0]);

        let mut settings = TWO_DAY_SETTINGS;
        settings[1] = 3;
        let result = solve(&settings, &REGULAR_CONFIG, &prices, &[0]).unwrap();
        assert_eq!(result.stop, Stop::StateLimit);
        assert_eq!(result.states, 3);
        assert_eq!(result.cost, Some(40));
        assert_eq!(result.orders, [0; 6]);

        settings[1] = 2;
        let result = solve(&settings, &REGULAR_CONFIG, &prices, &[0]).unwrap();
        assert_eq!(result.stop, Stop::StateLimit);
        assert_eq!(result.states, 2);
        assert_eq!(result.cost, None);
        assert!(result.orders.is_empty());

        settings[0] = 0;
        let result = solve(&settings, &REGULAR_CONFIG, &prices, &[0]).unwrap();
        assert_eq!(result.stop, Stop::TimeLimit);
        assert_eq!(result.states, 0);
        assert_eq!(result.cost, None);
        assert!(result.orders.is_empty());
    }

    #[test]
    fn signed_marginal_prices_and_fifo_inventory_costs() {
        let result = solve(&TWO_DAY_SETTINGS, &REGULAR_CONFIG, &[0, -2, 0, 0], &[0]).unwrap();
        assert_eq!(result.cost, Some(-8));

        let settings = [1_000, 100, 2, 1, 1, 1, 0, 2, 3, 10, 3, 5];
        let config = [2, 4, 1, 3, 0, 0, 0, 0, 0, 0];
        let result = solve(&settings, &config, &[0], &[2, 2]).unwrap();
        assert_eq!(result.cost, Some(29));
        assert_eq!(result.orders, [0, 0]);

        let result = solve(&settings, &config, &[0], &[2, 3]).unwrap();
        assert_eq!(result.stop, Stop::Infeasible);
        assert_eq!(result.cost, None);
        assert!(result.orders.is_empty());
    }

    #[test]
    fn existing_express_orders_share_the_fee_and_use_quota() {
        let mut settings = TWO_DAY_SETTINGS;
        settings[6] = 1;
        let config = [
            4, 2, 0, 0, 0, 1, 0, 1, 0, 0, // root
            2, 2, 1, 1, 0, 1, 1, 0, 0, 0, // left
            2, 2, 1, 1, 0, 1, 0, 0, 0, 0, // right
        ];
        let result = solve(&settings, &config, &[0; 3], &[0]).unwrap();
        assert_eq!(result.stop, Stop::Complete);
        assert_eq!(result.cost, Some(14));
        assert_eq!(result.orders, [0, 0, 0, 1, 0, 1]);
    }

    #[test]
    fn malformed_inputs_and_unsafe_cost_bounds_are_rejected() {
        let config = [2, 1, i64::MAX, 0, 0, 0, 0, 0, 0, 0];
        assert!(matches!(
            solve(&TWO_DAY_SETTINGS, &config, &[0], &[0]),
            Err(Error::Overflow)
        ));
        for (config, prices, initial) in [
            (&REGULAR_CONFIG[..20], &[0; 4][..], &[0][..]),
            (&REGULAR_CONFIG[..], &[0; 3][..], &[0][..]),
            (&REGULAR_CONFIG[..], &[0; 5][..], &[0][..]),
            (&REGULAR_CONFIG[..], &[0; 4][..], &[256][..]),
        ] {
            assert!(matches!(
                solve(&TWO_DAY_SETTINGS, config, prices, initial),
                Err(Error::InvalidInput(_))
            ));
        }
    }
}
