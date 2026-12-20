//! Exact FIFO replay of dense order policies on complete binary demand trees.
//!
//! Nodes are breadth-first, starting at zero. Demand rows `2 * node` and
//! `2 * node + 1` produce children `2 * node + 1` and `2 * node + 2`.
//! The objective is the sum of costs over all root-to-leaf paths.

use std::{fmt, ops::Range, thread};

pub mod item_dp;

/// An item with stock ordered from earliest to latest expiry.
#[derive(Clone, Debug)]
pub struct Item {
    pub initial: Vec<u64>,
    pub pack: u64,
    pub volume: u64,
    pub supplier: usize,
    pub lead: u64,
    pub minimum: u64,
    pub regular: u64,
    pub express: u64,
    pub hold: u64,
    pub expire: u64,
    pub lost: u64,
}

/// A regular-order fee and a per-pack rebate that applies at the threshold.
#[derive(Clone, Debug)]
pub struct Supplier {
    pub fee: u64,
    pub threshold: u64,
    pub rebate: u64,
}

/// Input for a prepared [`Instance`]. Demand is a flat row-major matrix with
/// two rows per decision node and one column per item.
#[derive(Clone, Debug)]
pub struct InstanceData {
    pub days: usize,
    pub cold_capacity: u64,
    pub regular_capacity: Vec<u64>,
    pub express_capacity: Vec<u64>,
    pub express_days: u64,
    pub express_fee: u64,
    pub suppliers: Vec<Supplier>,
    pub items: Vec<Item>,
    pub demand: Vec<u64>,
}

/// Two flat row-major matrices, each with one row per node and one column
/// per item. Entries are whole packs.
#[derive(Clone, Copy, Debug)]
pub struct Orders<'a> {
    pub regular: &'a [u64],
    pub express: &'a [u64],
}

#[derive(Debug)]
pub enum Error {
    InvalidInstance(&'static str),
    InvalidOrders(&'static str),
    ExpressQuota { node: usize },
    OrderCapacity { node: usize },
    IllegalRegular { node: usize, item: usize },
    ColdCapacity { node: usize },
    Overflow,
    InvalidWorkers,
    WorkerSpawn(std::io::Error),
    WorkerPanicked,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInstance(message) | Self::InvalidOrders(message) => f.write_str(message),
            Self::ExpressQuota { node } => write!(f, "express-day quota exceeded at node {node}"),
            Self::OrderCapacity { node } => write!(f, "order capacity exceeded at node {node}"),
            Self::IllegalRegular { node, item } => {
                write!(f, "illegal regular order at node {node}, item {item}")
            }
            Self::ColdCapacity { node } => write!(f, "cold capacity exceeded at node {node}"),
            Self::Overflow => f.write_str("perishable evaluation integer range exceeded"),
            Self::InvalidWorkers => f.write_str("workers must be at least 1"),
            Self::WorkerSpawn(error) => write!(f, "could not start evaluation worker: {error}"),
            Self::WorkerPanicked => f.write_str("evaluation worker panicked"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::WorkerSpawn(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct PreparedItem {
    item: Item,
    ages: Range<usize>,
    pack_volume: u128,
}

/// Validated, reusable replay data. Evaluation uses unsigned 128-bit stock
/// arithmetic and signed 128-bit cost arithmetic with checked intermediates.
#[derive(Debug)]
pub struct Instance {
    days: usize,
    nodes: usize,
    order_len: usize,
    cold_capacity: u64,
    regular_capacity: Vec<u64>,
    express_capacity: Vec<u64>,
    express_days: u64,
    express_fee: u64,
    suppliers: Vec<Supplier>,
    items: Vec<PreparedItem>,
    demand: Vec<u64>,
    initial: Vec<u128>,
    scratch_len: usize,
}

impl Instance {
    /// Check input shapes, shelf lives, pack sizes and supplier references.
    pub fn new(data: InstanceData) -> Result<Self, Error> {
        if data.days >= usize::BITS as usize {
            return Err(Error::Overflow);
        }
        let nodes = (1usize << data.days) - 1;
        if data.regular_capacity.len() != data.days || data.express_capacity.len() != data.days {
            return Err(Error::InvalidInstance(
                "capacity vectors must have one entry per day",
            ));
        }
        let order_len = nodes.checked_mul(data.items.len()).ok_or(Error::Overflow)?;
        if data.demand.len() != order_len.checked_mul(2).ok_or(Error::Overflow)? {
            return Err(Error::InvalidInstance(
                "demand must have two rows per decision node and one column per item",
            ));
        }
        let mut items = Vec::with_capacity(data.items.len());
        let mut initial = Vec::new();
        for item in data.items {
            if item.initial.is_empty() {
                return Err(Error::InvalidInstance(
                    "initial must contain at least one age bucket",
                ));
            }
            if item.pack == 0 {
                return Err(Error::InvalidInstance("pack must be positive"));
            }
            if item.supplier >= data.suppliers.len() {
                return Err(Error::InvalidInstance("unknown supplier"));
            }
            let start = initial.len();
            initial.extend(item.initial.iter().copied().map(u128::from));
            items.push(PreparedItem {
                pack_volume: u128::from(item.pack) * u128::from(item.volume),
                item,
                ages: start..initial.len(),
            });
        }
        let scratch_len = (data.days + 1)
            .checked_mul(initial.len())
            .ok_or(Error::Overflow)?;
        Ok(Self {
            days: data.days,
            nodes,
            order_len,
            cold_capacity: data.cold_capacity,
            regular_capacity: data.regular_capacity,
            express_capacity: data.express_capacity,
            express_days: data.express_days,
            express_fee: data.express_fee,
            suppliers: data.suppliers,
            items,
            demand: data.demand,
            initial,
            scratch_len,
        })
    }

    pub fn nodes(&self) -> usize {
        self.nodes
    }

    pub fn width(&self) -> usize {
        self.items.len()
    }

    /// Return the checked cost of one policy.
    pub fn evaluate(&self, orders: Orders<'_>) -> Result<i128, Error> {
        Scratch::default().evaluate(self, orders)
    }

    /// Evaluate each policy independently, preserving input order and errors.
    /// The worker count includes the calling thread and is an upper bound:
    /// at most one thread per policy and per CPU available to the process.
    pub fn evaluate_batch(
        &self,
        orders: &[Orders<'_>],
        workers: usize,
    ) -> Result<Vec<Result<i128, Error>>, Error> {
        if workers == 0 {
            return Err(Error::InvalidWorkers);
        }
        let workers = batch_threads(workers, orders.len());
        if workers <= 1 {
            return Ok(self.evaluate_chunk(orders));
        }
        let chunk_size = orders.len() / workers;
        let extra = orders.len() % workers;
        thread::scope(|scope| {
            let (first, mut remaining) = orders.split_at(chunk_size + usize::from(extra > 0));
            let mut handles = Vec::with_capacity(workers - 1);
            for worker in 1..workers {
                let (chunk, rest) = remaining.split_at(chunk_size + usize::from(worker < extra));
                remaining = rest;
                let handle = thread::Builder::new()
                    .spawn_scoped(scope, move || self.evaluate_chunk(chunk))
                    .map_err(Error::WorkerSpawn)?;
                handles.push(handle);
            }
            let mut results = Vec::with_capacity(orders.len());
            let mut scratch = Scratch::default();
            results.extend(first.iter().map(|&orders| scratch.evaluate(self, orders)));
            for handle in handles {
                results.extend(handle.join().map_err(|_| Error::WorkerPanicked)?);
            }
            Ok(results)
        })
    }

    fn evaluate_chunk(&self, chunk: &[Orders<'_>]) -> Vec<Result<i128, Error>> {
        let mut scratch = Scratch::default();
        chunk
            .iter()
            .map(|&orders| scratch.evaluate(self, orders))
            .collect()
    }

    fn row<'a>(&self, matrix: &'a [u64], row: usize) -> &'a [u64] {
        let start = row * self.width();
        &matrix[start..start + self.width()]
    }

    fn check_capacity(&self, orders: &[u64], capacity: u64, node: usize) -> Result<(), Error> {
        let mut remaining = u128::from(capacity);
        for (&quantity, item) in orders.iter().zip(&self.items) {
            remaining = u128::from(quantity)
                .checked_mul(item.pack_volume)
                .and_then(|volume| remaining.checked_sub(volume))
                .ok_or(Error::OrderCapacity { node })?;
        }
        Ok(())
    }

    fn receive(
        &self,
        orders: Orders<'_>,
        node: usize,
        day: usize,
        regular: &[u64],
        express: &[u64],
        morning: &mut [u128],
    ) -> Result<(), Error> {
        for (i, (&quantity, prepared)) in regular.iter().zip(&self.items).enumerate() {
            let item = &prepared.item;
            if quantity != 0 && (quantity < item.minimum || item.lead >= (self.days - day) as u64) {
                return Err(Error::IllegalRegular { node, item: i });
            }
        }
        let mut cold = u128::from(self.cold_capacity);
        for (i, prepared) in self.items.iter().enumerate() {
            let item = &prepared.item;
            let due = if item.lead <= day as u64 {
                let source = ((node + 1) >> item.lead) - 1;
                orders.regular[source * self.width() + i]
            } else {
                0
            };
            let stock = &mut morning[prepared.ages.clone()];
            let arrival = (u128::from(due) + u128::from(express[i]))
                .checked_mul(u128::from(item.pack))
                .ok_or(Error::Overflow)?;
            let newest = &mut stock[stock.len() - 1];
            *newest = newest.checked_add(arrival).ok_or(Error::Overflow)?;
            let volume = u128::from(item.volume);
            if volume != 0 {
                for &units in stock.iter() {
                    cold = units
                        .checked_mul(volume)
                        .and_then(|volume| cold.checked_sub(volume))
                        .ok_or(Error::ColdCapacity { node })?;
                }
            }
        }
        Ok(())
    }

    fn order_cost(
        &self,
        regular: &[u64],
        express: &[u64],
        express_used: bool,
        supplier_packs: &mut [u128],
    ) -> Result<i128, Error> {
        supplier_packs.fill(0);
        for (&quantity, item) in regular.iter().zip(&self.items) {
            supplier_packs[item.item.supplier] += u128::from(quantity);
        }
        let mut cost = 0i128;
        if express_used {
            cost = i128::from(self.express_fee);
        }
        for (supplier, &packs) in self.suppliers.iter().zip(supplier_packs.iter()) {
            if packs != 0 {
                cost = add(cost, i128::from(supplier.fee))?;
            }
        }
        for ((&r, &e), prepared) in regular.iter().zip(express).zip(&self.items) {
            let item = &prepared.item;
            let supplier = &self.suppliers[item.supplier];
            let rebate = if supplier_packs[item.supplier] >= u128::from(supplier.threshold) {
                supplier.rebate
            } else {
                0
            };
            let price = i128::from(item.regular) - i128::from(rebate);
            cost = add(cost, mul(i128::from(r), price)?)?;
            cost = add(cost, mul(i128::from(e), i128::from(item.express))?)?;
        }
        Ok(cost)
    }

    fn consume(
        &self,
        morning: &[u128],
        next: &mut [u128],
        demand: &[u64],
        terminal: bool,
    ) -> Result<i128, Error> {
        let mut cost = 0;
        for (prepared, &demand) in self.items.iter().zip(demand) {
            let stock = &morning[prepared.ages.clone()];
            let carry = &mut next[prepared.ages.clone()];
            let item = &prepared.item;
            let mut remaining = u128::from(demand);
            let mut carry_units = 0u128;
            for (age, &units) in stock.iter().enumerate() {
                let sold = units.min(remaining);
                remaining -= sold;
                let left = units - sold;
                if age == 0 {
                    cost = add(cost, charge(left, u128::from(item.expire))?)?;
                } else {
                    carry[age - 1] = left;
                    carry_units = carry_units.checked_add(left).ok_or(Error::Overflow)?;
                }
            }
            carry[stock.len() - 1] = 0;
            cost = add(cost, charge(remaining, u128::from(item.lost))?)?;
            let carry_cost = u128::from(item.hold) + u128::from(item.expire) * u128::from(terminal);
            cost = add(cost, charge(carry_units, carry_cost)?)?;
        }
        Ok(cost)
    }
}

#[derive(Default)]
struct Scratch {
    stock: Vec<u128>,
    supplier_packs: Vec<u128>,
}

impl Scratch {
    fn evaluate(&mut self, problem: &Instance, orders: Orders<'_>) -> Result<i128, Error> {
        if orders.regular.len() != problem.order_len {
            return Err(Error::InvalidOrders("regular matrix has incorrect size"));
        }
        if orders.express.len() != problem.order_len {
            return Err(Error::InvalidOrders("express matrix has incorrect size"));
        }
        if problem.days == 0 || problem.items.is_empty() {
            return Ok(0);
        }
        let additional = problem.scratch_len.saturating_sub(self.stock.len());
        self.stock
            .try_reserve_exact(additional)
            .map_err(|_| Error::Overflow)?;
        self.stock.resize(problem.scratch_len, 0);
        self.stock[..problem.initial.len()].copy_from_slice(&problem.initial);
        self.supplier_packs.resize(problem.suppliers.len(), 0);
        let mut replay = Replay {
            problem,
            orders,
            supplier_packs: &mut self.supplier_packs,
            objective: 0,
        };
        replay.node(0, 0, 0, &mut self.stock)?;
        Ok(replay.objective)
    }
}

struct Replay<'a, 'b> {
    problem: &'a Instance,
    orders: Orders<'a>,
    supplier_packs: &'b mut [u128],
    objective: i128,
}

impl Replay<'_, '_> {
    fn node(
        &mut self,
        node: usize,
        day: usize,
        express_used: u64,
        stock: &mut [u128],
    ) -> Result<(), Error> {
        let problem = self.problem;
        let regular = problem.row(self.orders.regular, node);
        let express = problem.row(self.orders.express, node);
        let express_order = express.iter().any(|&packs| packs != 0);
        let express_used = express_used + u64::from(express_order);
        if express_used > problem.express_days {
            return Err(Error::ExpressQuota { node });
        }
        problem.check_capacity(regular, problem.regular_capacity[day], node)?;
        problem.check_capacity(express, problem.express_capacity[day], node)?;
        let (morning, descendants) = stock.split_at_mut(problem.initial.len());
        problem.receive(self.orders, node, day, regular, express, morning)?;
        let remaining_days = problem.days - day - 1;
        let order_cost =
            problem.order_cost(regular, express, express_order, self.supplier_packs)?;
        self.objective = add(
            self.objective,
            mul(order_cost, 1i128 << (remaining_days + 1))?,
        )?;
        let terminal = remaining_days == 0;
        for edge in [2 * node + 1, 2 * node] {
            let demand = problem.row(&problem.demand, edge);
            let next = &mut descendants[..problem.initial.len()];
            let cost = problem.consume(morning, next, demand, terminal)?;
            self.objective = add(self.objective, mul(cost, 1i128 << remaining_days)?)?;
            if !terminal {
                self.node(edge + 1, day + 1, express_used, descendants)?;
            }
        }
        Ok(())
    }
}

fn charge(units: u128, cost: u128) -> Result<i128, Error> {
    i128::try_from(units.checked_mul(cost).ok_or(Error::Overflow)?).map_err(|_| Error::Overflow)
}

fn add(left: i128, right: i128) -> Result<i128, Error> {
    left.checked_add(right).ok_or(Error::Overflow)
}

fn mul(left: i128, right: i128) -> Result<i128, Error> {
    left.checked_mul(right).ok_or(Error::Overflow)
}

/// Threads used for a batch: never more than the policies or the CPUs the
/// process may use, so a large request cannot exhaust a thread limit.
fn batch_threads(requested: usize, policies: usize) -> usize {
    let available = thread::available_parallelism().map_or(1, usize::from);
    requested.min(policies).min(available)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Item {
        Item {
            initial: vec![0, 0],
            pack: 1,
            volume: 1,
            supplier: 0,
            lead: 0,
            minimum: 1,
            regular: 4,
            express: 6,
            hold: 1,
            expire: 5,
            lost: 5,
        }
    }

    fn data(days: usize, items: Vec<Item>, demand: Vec<u64>) -> InstanceData {
        InstanceData {
            days,
            cold_capacity: 3,
            regular_capacity: vec![2; days],
            express_capacity: vec![2; days],
            express_days: 1,
            express_fee: 2,
            suppliers: vec![Supplier {
                fee: 0,
                threshold: 0,
                rebate: 0,
            }],
            items,
            demand,
        }
    }

    fn orders<'a>(regular: &'a [u64], express: &'a [u64]) -> Orders<'a> {
        Orders { regular, express }
    }

    #[test]
    fn fifo_charges_carry_and_terminal_expiry_per_path() {
        let item = Item {
            initial: vec![2, 1],
            ..item()
        };
        let instance = Instance::new(data(2, vec![item], vec![1, 3, 0, 0, 0, 0])).unwrap();
        assert_eq!(instance.evaluate(orders(&[0; 3], &[0; 3])).unwrap(), 22);
    }

    #[test]
    fn stock_left_after_the_last_day_pays_holding_and_expiry() {
        let item = Item {
            initial: vec![0, 0, 2],
            ..item()
        };
        let instance = Instance::new(data(1, vec![item], vec![0, 0])).unwrap();
        assert_eq!(instance.evaluate(orders(&[0], &[0])).unwrap(), 24);
    }

    #[test]
    fn regular_orders_below_the_minimum_are_illegal() {
        let instance = Instance::new(data(
            1,
            vec![Item {
                minimum: 2,
                ..item()
            }],
            vec![0, 0],
        ))
        .unwrap();
        assert!(matches!(
            instance.evaluate(orders(&[1], &[0])),
            Err(Error::IllegalRegular { node: 0, item: 0 })
        ));
        assert!(instance.evaluate(orders(&[2], &[0])).is_ok());
    }

    #[test]
    fn batch_reuses_scratch_and_preserves_results_with_bounded_parallelism() {
        let item = Item {
            lead: 1,
            lost: 12,
            ..item()
        };
        let instance = Instance::new(data(2, vec![item], vec![0, 0, 1, 1, 2, 2])).unwrap();
        let policies = [
            orders(&[1, 0, 0], &[0, 0, 1]),
            orders(&[0, 1, 0], &[0; 3]),
            orders(&[0; 3], &[0; 3]),
            orders(&[0; 3], &[0, 0, 3]),
            orders(&[1, 0, 0], &[0; 3]),
        ];
        for workers in [1, 2, 3, 99] {
            let costs = instance.evaluate_batch(&policies, workers).unwrap();
            assert_eq!(costs.len(), policies.len());
            assert_eq!(*costs[0].as_ref().unwrap(), 32);
            assert!(matches!(
                costs[1],
                Err(Error::IllegalRegular { node: 1, item: 0 })
            ));
            assert_eq!(*costs[2].as_ref().unwrap(), 72);
            assert!(matches!(costs[3], Err(Error::OrderCapacity { node: 2 })));
            assert_eq!(*costs[4].as_ref().unwrap(), 40);
        }
        assert!(instance.evaluate_batch(&[], 4).unwrap().is_empty());
        let available = thread::available_parallelism().map_or(1, usize::from);
        assert_eq!(batch_threads(usize::MAX, 20_000), available.min(20_000));
        assert_eq!(batch_threads(usize::MAX, 1), 1);
        assert_eq!(batch_threads(1, 20_000), 1);
        assert_eq!(batch_threads(4, 0), 0);
        assert!(matches!(
            instance.evaluate_batch(&[], 0),
            Err(Error::InvalidWorkers)
        ));
    }

    #[test]
    fn shipment_and_cold_caps_and_express_quota_are_independent() {
        let delayed = Item {
            lead: 1,
            initial: vec![0, 2],
            ..item()
        };
        let mut input = data(2, vec![delayed], vec![2, 0, 0, 0, 0, 0]);
        input.cold_capacity = 2;
        let instance = Instance::new(input).unwrap();
        assert!(matches!(
            instance.evaluate(orders(&[1, 0, 0], &[0; 3])),
            Err(Error::ColdCapacity { node: 2 })
        ));
        assert!(matches!(
            instance.evaluate(orders(&[3, 0, 0], &[0; 3])),
            Err(Error::OrderCapacity { node: 0 })
        ));

        let instance = Instance::new(data(2, vec![item()], vec![0; 6])).unwrap();
        assert!(instance.evaluate(orders(&[0; 3], &[0, 1, 1])).is_ok());
        assert!(matches!(
            instance.evaluate(orders(&[0; 3], &[1, 1, 0])),
            Err(Error::ExpressQuota { node: 1 })
        ));
    }

    #[test]
    fn supplier_rebate_uses_all_packs_and_can_make_total_cost_negative() {
        let mut input = data(1, vec![item(), item()], vec![1; 4]);
        input.suppliers[0] = Supplier {
            fee: 1,
            threshold: 2,
            rebate: 9,
        };
        let instance = Instance::new(input).unwrap();
        assert_eq!(instance.evaluate(orders(&[1, 0], &[0, 0])).unwrap(), 20);
        assert_eq!(instance.evaluate(orders(&[1, 1], &[0, 0])).unwrap(), -18);
    }

    #[test]
    fn shape_errors_and_empty_trees_are_safe() {
        let mut bad = data(1, vec![item()], vec![]);
        assert!(matches!(
            Instance::new(bad.clone()),
            Err(Error::InvalidInstance(_))
        ));
        bad.demand = vec![0, 0];
        bad.items[0].initial.clear();
        assert!(matches!(Instance::new(bad), Err(Error::InvalidInstance(_))));
        let instance = Instance::new(data(0, vec![item()], vec![])).unwrap();
        assert_eq!((instance.nodes(), instance.width()), (0, 1));
        assert_eq!(instance.evaluate(orders(&[], &[])).unwrap(), 0);
        assert!(matches!(
            instance.evaluate(orders(&[0], &[])),
            Err(Error::InvalidOrders(_))
        ));
        let instance = Instance::new(data(4, vec![], vec![])).unwrap();
        assert_eq!((instance.nodes(), instance.width()), (15, 0));
        assert_eq!(instance.evaluate(orders(&[], &[])).unwrap(), 0);
    }

    #[test]
    fn arithmetic_is_exact_past_u64_and_reports_overflow() {
        let mut input = data(1, vec![Item { lost: 1, ..item() }], vec![u64::MAX; 2]);
        let instance = Instance::new(input.clone()).unwrap();
        assert_eq!(
            instance.evaluate(orders(&[0], &[0])).unwrap(),
            2 * i128::from(u64::MAX)
        );
        input.items[0].lost = u64::MAX;
        let instance = Instance::new(input.clone()).unwrap();
        assert!(matches!(
            instance.evaluate(orders(&[0], &[0])),
            Err(Error::Overflow)
        ));
        input.items[0].pack = u64::MAX;
        input.items[0].volume = u64::MAX;
        let instance = Instance::new(input).unwrap();
        assert!(matches!(
            instance.evaluate(orders(&[u64::MAX], &[0])),
            Err(Error::OrderCapacity { node: 0 })
        ));
    }
}
