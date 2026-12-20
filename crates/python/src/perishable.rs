//! Python adapter for checked scenario-tree policy replay.

use lp_ip_craft_native::perishable::{
    Error, Instance, InstanceData, Item, Orders, Supplier, item_dp,
};
use pyo3::exceptions::{PyOverflowError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyInt, PyList, PyTuple};

#[derive(FromPyObject)]
struct ItemFields {
    initial: Vec<u64>,
    pack: u64,
    volume: u64,
    supplier: usize,
    lead: u64,
    minimum: u64,
    regular: u64,
    express: u64,
    hold: u64,
    expire: u64,
    lost: u64,
}

impl From<ItemFields> for Item {
    fn from(fields: ItemFields) -> Self {
        Self {
            initial: fields.initial,
            pack: fields.pack,
            volume: fields.volume,
            supplier: fields.supplier,
            lead: fields.lead,
            minimum: fields.minimum,
            regular: fields.regular,
            express: fields.express,
            hold: fields.hold,
            expire: fields.expire,
            lost: fields.lost,
        }
    }
}

#[derive(FromPyObject)]
struct SupplierFields {
    fee: u64,
    threshold: u64,
    rebate: u64,
}

#[derive(FromPyObject)]
struct InstanceFields {
    days: usize,
    cold: u64,
    caps: (Vec<u64>, Vec<u64>),
    quota: u64,
    express_fee: u64,
    suppliers: Vec<SupplierFields>,
    items: Vec<ItemFields>,
    demand: Vec<Vec<u64>>,
}

#[pyclass(frozen, module = "lp_ip_craft._native", name = "_PerishableBatch")]
struct PyPerishableBatch {
    instance: Instance,
}

type MatrixPair<'py> = (Bound<'py, PyList>, Bound<'py, PyList>);
type PackedOrders = (Vec<u64>, Vec<u64>);
type ReplayOutcome = (Option<i128>, bool);
type RawEdit<'py> = (
    Bound<'py, PyAny>,
    Bound<'py, PyAny>,
    Bound<'py, PyAny>,
    Bound<'py, PyAny>,
);

const RETRY: ReplayOutcome = (None, true);
const REJECT: ReplayOutcome = (None, false);
const MAX_PATCH_BYTES: usize = 4 * 1024 * 1024;

struct Edit {
    mode: usize,
    offset: usize,
    quantity: u64,
}

fn flatten(matrix: &Bound<'_, PyList>, nodes: usize, width: usize) -> PyResult<Vec<u64>> {
    if matrix.len() != nodes {
        return Err(PyValueError::new_err(
            "order row count differs from instance",
        ));
    }
    let mut result = Vec::with_capacity(nodes * width);
    for row in matrix.iter() {
        let row = row.cast::<PyList>()?;
        if row.len() != width {
            return Err(PyValueError::new_err(
                "order row width differs from instance",
            ));
        }
        for quantity in row.iter() {
            result.push(quantity.extract()?);
        }
    }
    Ok(result)
}

fn checked_edits(
    candidate: &Bound<'_, PyAny>,
    nodes: usize,
    width: usize,
) -> Result<Vec<Edit>, ReplayOutcome> {
    fn index(value: &Bound<'_, PyAny>) -> Result<usize, ReplayOutcome> {
        value
            .cast_exact::<PyInt>()
            .map_err(|_| REJECT)?
            .extract()
            .map_err(|_| REJECT)
    }

    candidate
        .extract::<Vec<RawEdit<'_>>>()
        .map_err(|_| REJECT)?
        .into_iter()
        .map(|(mode, node, item, quantity)| {
            let (mode, node, item) = (index(&mode)?, index(&node)?, index(&item)?);
            if mode > 1 || node >= nodes || item >= width {
                return Err(REJECT);
            }
            let quantity = quantity.cast_exact::<PyInt>().map_err(|_| REJECT)?;
            let quantity = quantity.extract().map_err(|_| RETRY)?;
            Ok(Edit {
                mode,
                offset: node * width + item,
                quantity,
            })
        })
        .collect()
}

fn evaluate_packed(
    instance: &Instance,
    transfers: &[PackedOrders],
    workers: usize,
) -> Result<Vec<ReplayOutcome>, Error> {
    let orders = transfers
        .iter()
        .map(|(regular, express)| Orders { regular, express })
        .collect::<Vec<_>>();
    let results = match instance.evaluate_batch(&orders, workers.min(orders.len())) {
        Err(Error::WorkerSpawn(_)) => instance.evaluate_batch(&orders, 1),
        result => result,
    }?;
    Ok(results
        .into_iter()
        .map(|outcome| match outcome {
            Ok(cost) => (Some(cost), false),
            Err(Error::Overflow) => RETRY,
            Err(_) => REJECT,
        })
        .collect())
}

#[pymethods]
impl PyPerishableBatch {
    #[new]
    fn new(py: Python<'_>, fields: InstanceFields) -> PyResult<Self> {
        let (regular_capacity, express_capacity) = fields.caps;
        let instance = py
            .detach(|| {
                Instance::new(InstanceData {
                    days: fields.days,
                    cold_capacity: fields.cold,
                    regular_capacity,
                    express_capacity,
                    express_days: fields.quota,
                    express_fee: fields.express_fee,
                    suppliers: fields
                        .suppliers
                        .into_iter()
                        .map(|s| Supplier {
                            fee: s.fee,
                            threshold: s.threshold,
                            rebate: s.rebate,
                        })
                        .collect(),
                    items: fields.items.into_iter().map(Item::from).collect(),
                    demand: fields.demand.into_iter().flatten().collect(),
                })
            })
            .map_err(|error| match error {
                Error::Overflow => PyOverflowError::new_err(error.to_string()),
                _ => PyValueError::new_err(error.to_string()),
            })?;
        Ok(Self { instance })
    }

    /// Return each cost and whether Python must retry in unbounded integers.
    fn evaluate(
        &self,
        py: Python<'_>,
        solutions: Vec<MatrixPair<'_>>,
        workers: usize,
    ) -> PyResult<Vec<ReplayOutcome>> {
        let mut transfers = Vec::with_capacity(solutions.len());
        let mut positions = Vec::with_capacity(solutions.len());
        let mut outcomes = vec![RETRY; solutions.len()];
        let (nodes, width) = (self.instance.nodes(), self.instance.width());
        for (position, (regular, express)) in solutions.into_iter().enumerate() {
            let pair = flatten(&regular, nodes, width)
                .and_then(|regular| Ok((regular, flatten(&express, nodes, width)?)));
            match pair {
                Ok(pair) => {
                    transfers.push(pair);
                    positions.push(position);
                }
                Err(error) if error.is_instance_of::<PyOverflowError>(py) => continue,
                Err(error) => return Err(error),
            }
        }
        if transfers.is_empty() {
            return Ok(outcomes);
        }
        let results = py
            .detach(|| evaluate_packed(&self.instance, &transfers, workers))
            .map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
        for (position, outcome) in positions.into_iter().zip(results) {
            outcomes[position] = outcome;
        }
        Ok(outcomes)
    }

    /// Replay ordered sparse changes against a single packed policy.
    fn evaluate_replacements(
        &self,
        py: Python<'_>,
        base_orders: MatrixPair<'_>,
        candidates: Vec<Bound<'_, PyAny>>,
        workers: usize,
    ) -> PyResult<Vec<ReplayOutcome>> {
        let (nodes, width) = (self.instance.nodes(), self.instance.width());
        let length = nodes * width;
        let base = flatten(&base_orders.0, nodes, width)
            .and_then(|regular| Ok((regular, flatten(&base_orders.1, nodes, width)?)));
        let base = match base {
            Ok(base) => base,
            Err(error) if error.is_instance_of::<PyOverflowError>(py) => {
                return Ok(vec![RETRY; candidates.len()]);
            }
            Err(error) => return Err(error),
        };
        let changes = candidates
            .iter()
            .map(|candidate| checked_edits(candidate, nodes, width))
            .collect::<Vec<_>>();
        let bytes_per_policy = length.saturating_mul(2 * std::mem::size_of::<u64>()).max(1);
        let chunk_size = (MAX_PATCH_BYTES / bytes_per_policy).max(1);
        py.detach(|| {
            let mut outcomes = vec![REJECT; changes.len()];
            for (changes, outcomes) in changes
                .chunks(chunk_size)
                .zip(outcomes.chunks_mut(chunk_size))
            {
                let mut positions = Vec::new();
                let mut transfers = Vec::new();
                for (position, edits) in changes.iter().enumerate() {
                    let edits = match edits {
                        Ok(edits) => edits,
                        Err(outcome) => {
                            outcomes[position] = *outcome;
                            continue;
                        }
                    };
                    let (mut regular, mut express) = base.clone();
                    for edit in edits {
                        if edit.mode == 0 {
                            regular[edit.offset] = edit.quantity;
                        } else {
                            express[edit.offset] = edit.quantity;
                        }
                    }
                    positions.push(position);
                    transfers.push((regular, express));
                }
                if !transfers.is_empty() {
                    for (position, outcome) in positions.into_iter().zip(evaluate_packed(
                        &self.instance,
                        &transfers,
                        workers,
                    )?) {
                        outcomes[position] = outcome;
                    }
                }
            }
            Ok(outcomes)
        })
        .map_err(|error: Error| PyRuntimeError::new_err(error.to_string()))
    }
}

fn dp_values(input: &Bound<'_, PyAny>, max: usize, field: &str) -> PyResult<Vec<i64>> {
    let check_length = |length| {
        if length > max {
            return Err(PyValueError::new_err(format!(
                "item DP {field} is too long"
            )));
        }
        Ok(())
    };
    let integer = |value: Bound<'_, PyAny>| value.cast_exact::<PyInt>()?.extract();
    if let Ok(list) = input.cast::<PyList>() {
        let length = list.len();
        check_length(length)?;
        return list.iter().take(length).map(integer).collect();
    }
    if let Ok(tuple) = input.cast::<PyTuple>() {
        check_length(tuple.len())?;
        return tuple.iter().map(integer).collect();
    }
    Err(PyTypeError::new_err(format!(
        "item DP {field} must be a list or tuple of integers"
    )))
}

type ItemDpOutcome = (u8, Option<i64>, usize, Vec<i64>);

#[pyfunction]
fn perishable_item_dp(
    py: Python<'_>,
    settings: &Bound<'_, PyAny>,
    config: &Bound<'_, PyAny>,
    prices: &Bound<'_, PyAny>,
    initial: &Bound<'_, PyAny>,
) -> PyResult<ItemDpOutcome> {
    let settings = dp_values(settings, item_dp::SETTINGS_LEN, "settings")?;
    let config = dp_values(config, item_dp::MAX_CONFIG_LEN, "config")?;
    let prices = dp_values(prices, item_dp::MAX_PRICES_LEN, "prices")?;
    let initial = dp_values(initial, item_dp::MAX_LOTS, "initial")?;
    py.detach(|| item_dp::solve(&settings, &config, &prices, &initial))
        .map(|result| (result.stop as u8, result.cost, result.states, result.orders))
        .map_err(|error| match error {
            item_dp::Error::InvalidInput(_) => PyValueError::new_err(error.to_string()),
            item_dp::Error::Overflow => PyOverflowError::new_err(error.to_string()),
            item_dp::Error::Reconstruction => PyRuntimeError::new_err(error.to_string()),
        })
}

pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyPerishableBatch>()?;
    module.add_function(wrap_pyfunction!(perishable_item_dp, module)?)
}
