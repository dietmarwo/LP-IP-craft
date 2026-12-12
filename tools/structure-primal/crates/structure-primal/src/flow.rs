use crate::arithmetic::{exact_divide, Sum};
use crate::budget::CHECK_INTERVAL;
use crate::model::allocate;
use crate::normalize::{normalize_validated, NormalizedRow, RowNormalization};
use crate::{Budget, InputError, Kind, Model, PrimitiveResult, StopReason};

// Within this range every integer can be reconstructed exactly in the original
// f64 vector. The residual network and balance shifts use wider integers.
const EXACT_LIMIT: i128 = 1 << 53;
const NUMERIC: FlowError = FlowError::Unsupported("unsupported flow arithmetic");

enum FlowError {
    Unsupported(&'static str),
    Miss(&'static str),
    Stop(StopReason),
}

type Result<T> = std::result::Result<T, FlowError>;

impl From<StopReason> for FlowError {
    fn from(reason: StopReason) -> Self {
        Self::Stop(reason)
    }
}

impl From<InputError> for FlowError {
    fn from(error: InputError) -> Self {
        match error {
            InputError::Interrupted(reason) => Self::Stop(reason),
            _ => Self::Unsupported("flow workspace allocation failed"),
        }
    }
}

pub(crate) fn construct(
    model: &Model,
    budget: &mut Budget<'_>,
) -> std::result::Result<PrimitiveResult, StopReason> {
    match build_candidate(model, budget) {
        Ok(values) => Ok(PrimitiveResult::Candidate(values)),
        Err(FlowError::Unsupported(reason)) => Ok(PrimitiveResult::Unsupported(reason)),
        Err(FlowError::Miss(reason)) => Ok(PrimitiveResult::Miss(reason)),
        Err(FlowError::Stop(reason)) => Err(reason),
    }
}

#[derive(Clone, Copy)]
struct Endpoint {
    node: usize,
    positive: bool,
}

#[derive(Clone, Copy)]
enum Incidence {
    Absent,
    Once(Endpoint),
    Arc(Endpoint, Endpoint),
}

struct Balance {
    rhs: i128,
    terms: Vec<(usize, f64)>,
}

struct Coupling {
    row: NormalizedRow,
    packing: Option<Packing>,
}

struct Packing {
    activation: Option<usize>,
    upper: f64,
    direction: f64,
}

struct Structure {
    balances: Vec<Balance>,
    couplings: Vec<Coupling>,
    incidence: Vec<Incidence>,
    inconsistent_constant: bool,
}

#[derive(Clone, Copy)]
struct Orientation {
    component: usize,
    reversed: bool,
}

struct Arc {
    column: usize,
    tail: usize,
    head: usize,
    lower: i128,
    capacity: Option<i128>,
    edge: usize,
}

fn integer(value: f64) -> Result<i128> {
    if value.abs() <= EXACT_LIMIT as f64 && value == value.trunc() {
        return Ok(value as i128);
    }
    Err(NUMERIC)
}

// Every finite nonzero f64 is an exact integer times a power of two. Use its
// least significant set bit so a common scale preserves relative arc costs.
fn binary_unit(value: f64) -> f64 {
    let bits = value.abs().to_bits();
    let biased_exponent = (bits >> 52) as i32;
    let fraction = bits & ((1_u64 << 52) - 1);
    let (significand, exponent) = if biased_exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1 << 52), biased_exponent - 1075)
    };
    let exponent = exponent + significand.trailing_zeros() as i32;
    let unit_bits = if exponent < -1022 {
        1 << (exponent + 1074)
    } else {
        ((exponent + 1023) as u64) << 52
    };
    f64::from_bits(unit_bits)
}

fn filled<T: Copy>(length: usize, value: T, budget: &mut Budget<'_>) -> Result<Vec<T>> {
    let mut buffer = allocate(length, budget)?;
    for start in (0..length).step_by(CHECK_INTERVAL) {
        let count = (length - start).min(CHECK_INTERVAL);
        budget.charge(count as u64)?;
        buffer.resize(start + count, value);
    }
    Ok(buffer)
}

fn detect(model: &Model, budget: &mut Budget<'_>) -> Result<Structure> {
    let mut balances = allocate(model.rows.len(), budget)?;
    let mut couplings = allocate(model.rows.len(), budget)?;
    let mut incidence = filled(model.kinds.len(), Incidence::Absent, budget)?;
    let mut inconsistent_constant = false;

    for row_id in 0..model.rows.len() {
        budget.charge(1)?;
        let row = &model.rows[row_id];
        if row.lo == f64::NEG_INFINITY && row.hi == f64::INFINITY {
            continue;
        }
        let row = normalize_validated(model, row_id, RowNormalization::default(), None, budget)?
            .ok_or(FlowError::Unsupported("unsupported flow row normalization"))?;
        if row.terms.is_empty() {
            inconsistent_constant |= row.lo > 0.0 || row.hi < 0.0;
            continue;
        }
        if row.lo != row.hi {
            couplings.push(Coupling { row, packing: None });
            continue;
        }

        let scale = row.terms[0].1.abs();
        let rhs = integer(exact_divide(row.lo, scale).ok_or(NUMERIC)?)?;
        let node = balances.len();
        for &(column, coefficient) in &row.terms {
            budget.charge(1)?;
            if coefficient.abs() != scale {
                return Err(FlowError::Unsupported("unsupported flow coefficient gain"));
            }
            let endpoint = Endpoint {
                node,
                positive: coefficient > 0.0,
            };
            incidence[column] = match incidence[column] {
                Incidence::Absent => Incidence::Once(endpoint),
                Incidence::Once(first) => Incidence::Arc(first, endpoint),
                Incidence::Arc(..) => {
                    return Err(FlowError::Unsupported(
                        "flow column has extra equality incidences",
                    ));
                }
            };
        }
        balances.push(Balance {
            rhs,
            terms: row.terms,
        });
    }
    if balances.is_empty() {
        return Err(FlowError::Unsupported("no flow balance block"));
    }
    for &entry in &incidence {
        budget.charge(1)?;
        if matches!(entry, Incidence::Once(_)) {
            return Err(FlowError::Unsupported(
                "flow column has an unmatched equality incidence",
            ));
        }
    }
    Ok(Structure {
        balances,
        couplings,
        incidence,
        inconsistent_constant,
    })
}

fn orient(structure: &Structure, budget: &mut Budget<'_>) -> Result<Vec<Option<Orientation>>> {
    let mut orientations = filled(structure.balances.len(), None, budget)?;
    let mut queue = allocate(structure.balances.len(), budget)?;
    for root in 0..orientations.len() {
        budget.charge(1)?;
        if orientations[root].is_some() {
            continue;
        }
        orientations[root] = Some(Orientation {
            component: root,
            reversed: false,
        });
        queue.clear();
        queue.push(root);
        let mut next = 0;
        while let Some(&node) = queue.get(next) {
            budget.charge(1)?;
            next += 1;
            let orientation = orientations[node].expect("queued flow node has an orientation");
            for &(column, coefficient) in &structure.balances[node].terms {
                budget.charge(1)?;
                let Incidence::Arc(first, second) = structure.incidence[column] else {
                    unreachable!("certified balance terms have two endpoints");
                };
                let other = if first.node == node { second } else { first };
                let reversed = orientation.reversed ^ ((coefficient > 0.0) == other.positive);
                match orientations[other.node] {
                    Some(existing) if existing.reversed != reversed => {
                        return Err(FlowError::Unsupported(
                            "contradictory flow row orientations",
                        ));
                    }
                    Some(_) => {}
                    None => {
                        orientations[other.node] = Some(Orientation {
                            component: root,
                            reversed,
                        });
                        queue.push(other.node);
                    }
                }
            }
        }
    }
    Ok(orientations)
}

fn find_activations(
    model: &Model,
    structure: &mut Structure,
    orientations: &[Option<Orientation>],
    budget: &mut Budget<'_>,
) -> Result<Vec<bool>> {
    let mut activations = filled(model.kinds.len(), false, budget)?;
    for coupling in &mut structure.couplings {
        budget.charge(1)?;
        let row = &coupling.row;
        let reversed = row.hi == f64::INFINITY && row.lo.is_finite();
        let direction = if reversed { -1.0 } else { 1.0 };
        let upper = if reversed { -row.lo } else { row.hi };
        let mut is_packing_link = reversed || (row.lo == f64::NEG_INFINITY && row.hi.is_finite());
        let mut component = None;
        let mut flag = None;
        for &(column, coefficient) in &row.terms {
            budget.charge(1)?;
            let coefficient = direction * coefficient;
            if let Incidence::Arc(first, _) = structure.incidence[column] {
                let row_component = orientations[first.node]
                    .expect("oriented flow node")
                    .component;
                if component.is_some_and(|other| other != row_component) {
                    return Err(FlowError::Unsupported(
                        "unsupported coupling across flow components",
                    ));
                }
                component = Some(row_component);
                is_packing_link &= coefficient > 0.0;
            } else {
                is_packing_link &=
                    flag.is_none() && model.kinds[column] == Kind::Binary && coefficient < 0.0;
                flag = Some(column);
            }
        }
        if is_packing_link {
            coupling.packing = Some(Packing {
                activation: flag,
                upper,
                direction,
            });
            if let Some(column) = flag {
                activations[column] = true;
            }
        }
    }
    Ok(activations)
}

fn packing_costs(
    couplings: &[Coupling],
    values: &[f64],
    budget: &mut Budget<'_>,
) -> Result<Option<Vec<i128>>> {
    'couplings: for coupling in couplings {
        budget.charge(1)?;
        let Some(packing) = &coupling.packing else {
            continue;
        };
        if packing.activation.is_some() {
            continue;
        }
        let mut scale = f64::INFINITY;
        for &(_, coefficient) in &coupling.row.terms {
            budget.charge(1)?;
            scale = scale.min(binary_unit(coefficient));
        }
        let Some(scaled_upper) = exact_divide(packing.upper, scale) else {
            continue;
        };
        let Ok(upper) = integer(scaled_upper.floor()) else {
            continue;
        };
        let weight = |coefficient| {
            integer(exact_divide(packing.direction * coefficient, scale).ok_or(NUMERIC)?)
        };
        let mut activity = 0_i128;
        for &(column, coefficient) in &coupling.row.terms {
            budget.charge(1)?;
            let Ok(weight) = weight(coefficient) else {
                continue 'couplings;
            };
            let term = weight
                .checked_mul(integer(values[column])?)
                .ok_or(NUMERIC)?;
            activity = activity.checked_add(term).ok_or(NUMERIC)?;
        }
        if activity > upper {
            let mut costs = filled(values.len(), 0_i128, budget)?;
            for &(column, coefficient) in &coupling.row.terms {
                budget.charge(1)?;
                costs[column] = weight(coefficient)?;
            }
            return Ok(Some(costs));
        }
    }
    Ok(None)
}

fn build_candidate(model: &Model, budget: &mut Budget<'_>) -> Result<Vec<f64>> {
    let mut structure = detect(model, budget)?;
    let orientations = orient(&structure, budget)?;
    let activations = find_activations(model, &mut structure, &orientations, budget)?;
    if structure.inconsistent_constant {
        return Err(FlowError::Miss("inconsistent constant flow row"));
    }
    let mut values = allocate(model.kinds.len(), budget)?;
    let mut arcs = allocate(model.kinds.len(), budget)?;
    let mut adjusted = allocate(structure.balances.len(), budget)?;
    for (balance, orientation) in structure.balances.iter().zip(&orientations) {
        budget.charge(1)?;
        adjusted.push(if orientation.expect("oriented flow node").reversed {
            balance.rhs.checked_neg().ok_or(NUMERIC)?
        } else {
            balance.rhs
        });
    }
    for (column, incidence) in structure.incidence.iter().enumerate() {
        budget.charge(1)?;
        let kind = model.kinds[column];
        let lo = model.lower[column];
        let hi = model.upper[column];
        if lo == hi {
            if (kind == Kind::Integer && lo != lo.trunc())
                || (kind == Kind::Binary && lo != 0.0 && lo != 1.0)
            {
                return Err(FlowError::Miss("fixed flow column violates its domain"));
            }
            values.push(lo);
            continue;
        }
        let Incidence::Arc(first, second) = *incidence else {
            if !activations[column] {
                return Err(FlowError::Unsupported("unsupported non-arc flow column"));
            }
            if lo <= 0.0 && 0.0 <= hi {
                values.push(0.0);
            } else if lo <= 1.0 && 1.0 <= hi {
                values.push(1.0);
            } else {
                return Err(FlowError::Miss("flow activation has no binary value"));
            }
            continue;
        };
        let (lo, hi) = if kind == Kind::Binary {
            (lo.max(0.0).ceil(), hi.min(1.0).floor())
        } else if kind == Kind::Integer {
            (lo.ceil(), hi.floor())
        } else {
            (lo, hi)
        };
        if lo > hi {
            return Err(FlowError::Miss("flow arc has an empty integer domain"));
        }
        let lower = integer(lo)?;
        let capacity = if hi == f64::INFINITY {
            None
        } else {
            Some(integer(hi)?.checked_sub(lower).ok_or(NUMERIC)?)
        };
        let positive = first.positive
            ^ orientations[first.node]
                .expect("oriented flow node")
                .reversed;
        let (tail, head) = if positive {
            (second.node, first.node)
        } else {
            (first.node, second.node)
        };
        // Bx = b with x = lower + z and +1 at the head gives Bz = b - B lower.
        adjusted[tail] = adjusted[tail].checked_add(lower).ok_or(NUMERIC)?;
        adjusted[head] = adjusted[head].checked_sub(lower).ok_or(NUMERIC)?;
        arcs.push(Arc {
            column,
            tail,
            head,
            lower,
            capacity,
            edge: 0,
        });
        values.push(lo);
    }

    realize_flow(
        &mut values,
        &mut arcs,
        &structure.balances,
        &adjusted,
        &orientations,
        None,
        budget,
    )?;
    // Try one reflow when a pure integral packing row rejects the first
    // network point. Its minimum-usage flow can still fail other original rows.
    if let Some(costs) = packing_costs(&structure.couplings, &values, budget)? {
        realize_flow(
            &mut values,
            &mut arcs,
            &structure.balances,
            &adjusted,
            &orientations,
            Some(&costs),
            budget,
        )?;
    }
    for coupling in structure.couplings {
        budget.charge(1)?;
        let Some(packing) = coupling.packing else {
            continue;
        };
        let Some(flag) = packing.activation else {
            continue;
        };
        if values[flag] == 1.0 || model.lower[flag] > 1.0 || model.upper[flag] < 1.0 {
            continue;
        }
        let mut total = Sum::new();
        for (column, coefficient) in coupling.row.terms {
            budget.charge(1)?;
            total
                .add_product(packing.direction * coefficient, values[column])
                .ok_or(NUMERIC)?;
        }
        if total
            .result()
            .ok_or(NUMERIC)?
            .violation(f64::NEG_INFINITY, packing.upper)
            > 0.0
        {
            values[flag] = 1.0;
        }
    }
    // Couplings that this constructor cannot satisfy are checked on the full
    // original model by the same verifier that handles every other candidate.
    budget.check()?;
    Ok(values)
}

#[derive(Clone, Copy)]
struct Edge {
    to: usize,
    reverse: usize,
    remaining: i128,
    cost: i128,
}

type Network = [Vec<Edge>];
type Parent = Option<(usize, usize)>;

fn add_edge(graph: &mut Network, from: usize, to: usize, remaining: i128, cost: i128) -> usize {
    let forward = graph[from].len();
    let reverse = graph[to].len();
    graph[from].push(Edge {
        to,
        reverse,
        remaining,
        cost,
    });
    graph[to].push(Edge {
        to: from,
        reverse: forward,
        remaining: 0,
        cost: -cost,
    });
    forward
}

fn realize_flow(
    values: &mut [f64],
    arcs: &mut [Arc],
    balances: &[Balance],
    adjusted: &[i128],
    orientations: &[Option<Orientation>],
    costs: Option<&[i128]>,
    budget: &mut Budget<'_>,
) -> Result<()> {
    let mut component_balance = filled(balances.len(), 0_i128, budget)?;
    let mut supply_nodes = 0;
    let mut demand_nodes = 0;
    let mut demand = 0_i128;
    for (&rhs, orientation) in adjusted.iter().zip(orientations) {
        budget.charge(1)?;
        let component = orientation.expect("oriented flow node").component;
        component_balance[component] = component_balance[component]
            .checked_add(rhs)
            .ok_or(NUMERIC)?;
        if rhs < 0 {
            supply_nodes += 1;
        } else if rhs > 0 {
            demand_nodes += 1;
            demand = demand.checked_add(rhs).ok_or(NUMERIC)?;
        }
    }
    for balance in component_balance {
        budget.charge(1)?;
        if balance != 0 {
            return Err(FlowError::Miss(
                "flow component has unbalanced supply and demand",
            ));
        }
    }
    if demand == 0 {
        return Ok(());
    }

    let source = balances.len();
    let sink = source.checked_add(1).ok_or(NUMERIC)?;
    let mut graph = allocate(sink.checked_add(1).ok_or(NUMERIC)?, budget)?;
    for (balance, &rhs) in balances.iter().zip(adjusted) {
        budget.charge(1)?;
        let degree = balance
            .terms
            .len()
            .checked_add(usize::from(rhs != 0))
            .ok_or(NUMERIC)?;
        graph.push(allocate(degree, budget)?);
    }
    graph.push(allocate(supply_nodes, budget)?);
    graph.push(allocate(demand_nodes, budget)?);
    for arc in &mut *arcs {
        budget.charge(1)?;
        // Every augmentation sends at most the still-unmet demand, so the
        // total demand is a sufficient bound on any unbounded residual arc.
        let capacity = arc.capacity.unwrap_or(demand);
        let cost = costs.map_or(0, |weights| weights[arc.column]);
        arc.edge = add_edge(&mut graph, arc.tail, arc.head, capacity, cost);
    }
    for (node, &rhs) in adjusted.iter().enumerate() {
        budget.charge(1)?;
        if rhs < 0 {
            add_edge(
                &mut graph,
                source,
                node,
                rhs.checked_neg().ok_or(NUMERIC)?,
                0,
            );
        } else if rhs > 0 {
            add_edge(&mut graph, node, sink, rhs, 0);
        }
    }
    augment(&mut graph, source, sink, demand, costs.is_some(), budget)?;
    for arc in arcs {
        budget.charge(1)?;
        let edge = graph[arc.tail][arc.edge];
        let flow = graph[arc.head][edge.reverse].remaining;
        let value = arc.lower.checked_add(flow).ok_or(NUMERIC)?;
        if !(-EXACT_LIMIT..=EXACT_LIMIT).contains(&value) {
            return Err(NUMERIC);
        }
        values[arc.column] = value as f64;
    }
    Ok(())
}

fn augment(
    graph: &mut Network,
    source: usize,
    sink: usize,
    mut demand: i128,
    cost_guided: bool,
    budget: &mut Budget<'_>,
) -> Result<()> {
    let mut parents = filled(graph.len(), None, budget)?;
    let mut distances = cost_guided
        .then(|| filled(graph.len(), None, budget))
        .transpose()?;
    let mut queue = allocate(if cost_guided { 0 } else { graph.len() }, budget)?;
    while demand > 0 {
        budget.charge(1)?;
        if let Some(distances) = distances.as_mut() {
            least_cost_path(graph, source, sink, &mut parents, distances, budget)?;
        } else {
            shortest_path(graph, source, sink, &mut parents, &mut queue, budget)?;
        }
        if parents[sink].is_none() {
            return Err(FlowError::Miss("flow residual network cannot meet demand"));
        }
        let mut amount = demand;
        let mut node = sink;
        while node != source {
            budget.charge(1)?;
            let (parent, index) = parents[node].expect("reachable flow node has a parent");
            amount = amount.min(graph[parent][index].remaining);
            node = parent;
        }
        node = sink;
        while node != source {
            budget.charge(1)?;
            let (parent, index) = parents[node].expect("reachable flow node has a parent");
            let edge = &mut graph[parent][index];
            edge.remaining = edge.remaining.checked_sub(amount).ok_or(NUMERIC)?;
            let reverse_index = edge.reverse;
            let reverse = &mut graph[node][reverse_index];
            reverse.remaining = reverse.remaining.checked_add(amount).ok_or(NUMERIC)?;
            node = parent;
        }
        demand = demand.checked_sub(amount).ok_or(NUMERIC)?;
    }
    Ok(())
}

fn shortest_path(
    graph: &Network,
    source: usize,
    sink: usize,
    parents: &mut [Parent],
    queue: &mut Vec<usize>,
    budget: &mut Budget<'_>,
) -> Result<()> {
    for node in queue.drain(..) {
        budget.charge(1)?;
        parents[node] = None;
    }
    queue.push(source);
    parents[source] = Some((source, 0));
    let mut next = 0;
    while let Some(&node) = queue.get(next) {
        budget.charge(1)?;
        next += 1;
        for (index, edge) in graph[node].iter().enumerate() {
            budget.charge(1)?;
            if edge.remaining > 0 && parents[edge.to].is_none() {
                parents[edge.to] = Some((node, index));
                queue.push(edge.to);
                if edge.to == sink {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

fn least_cost_path(
    graph: &Network,
    source: usize,
    sink: usize,
    parents: &mut [Parent],
    distances: &mut [Option<i128>],
    budget: &mut Budget<'_>,
) -> Result<()> {
    for (parent, distance) in parents.iter_mut().zip(distances.iter_mut()) {
        budget.charge(1)?;
        *parent = None;
        *distance = None;
    }
    distances[source] = Some(0);
    // Reverse residual costs are negative. Bellman-Ford uses a bounded number
    // of passes. The initial costs are nonnegative, and each least-cost
    // augmentation preserves the absence of negative residual cycles.
    for _ in 1..graph.len() {
        let mut improved = false;
        for (node, edges) in graph.iter().enumerate() {
            budget.charge(1)?;
            let Some(distance) = distances[node] else {
                continue;
            };
            if node == sink {
                continue;
            }
            for (index, edge) in edges.iter().enumerate() {
                budget.charge(1)?;
                if edge.remaining == 0 || edge.to == source {
                    continue;
                }
                let next = distance.checked_add(edge.cost).ok_or(NUMERIC)?;
                if distances[edge.to].is_none_or(|current| next < current) {
                    distances[edge.to] = Some(next);
                    parents[edge.to] = Some((node, index));
                    improved = true;
                }
            }
        }
        if !improved {
            break;
        }
    }
    Ok(())
}
