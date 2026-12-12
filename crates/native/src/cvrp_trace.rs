//! Optional live observations used by the CVRP benchmark driver.

use lp_ip_craft::{Model, Status};
use std::cell::Cell;

pub enum Event<'a> {
    PresolveStart {
        columns: usize,
        rows: usize,
        nonzeros: usize,
    },
    PresolveEnd {
        columns: usize,
        rows: usize,
        nonzeros: usize,
    },
    RootLpStart {
        columns: usize,
        rows: usize,
    },
    RootLpEnd {
        status: Status,
        pivots: u64,
    },
    RootBound {
        nodes: u64,
        pivots: u64,
        bound: Option<f64>,
    },
    Branch {
        column: usize,
        nodes: u64,
        pivots: u64,
    },
    NodeProgress {
        nodes: u64,
        pivots: u64,
    },
    StartRejected {
        model: &'a Model,
        point: &'a [f64],
    },
    Incumbent {
        // The unreduced model for this invocation. Internal component and
        // postsolve invocations may have their own original model.
        model: &'a Model,
        source: &'static str,
        objective: f64,
        nodes: u64,
        pivots: u64,
        point: &'a [f64],
    },
}

type Observer = for<'a> fn(Event<'a>);
thread_local! {
    static OBSERVER: Cell<Option<Observer>> = const { Cell::new(None) };
}

pub fn observe(observer: Option<Observer>) {
    OBSERVER.with(|slot| slot.set(observer));
}

pub(crate) fn emit(event: Event<'_>) {
    if let Some(observer) = OBSERVER.with(Cell::get) {
        observer(event);
    }
}
