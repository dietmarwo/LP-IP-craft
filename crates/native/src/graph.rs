//! Shared sparse graph construction for the assignment and selection kernels.

/// Sorted, deduplicated adjacency lists without storing a second edge list.
pub(crate) fn undirected_csr(n: usize, edges: &[(usize, usize)]) -> (Vec<usize>, Vec<usize>) {
    let mut ptr = vec![0; n + 1];
    for &(u, v) in edges {
        ptr[u + 1] += 1;
        ptr[v + 1] += 1;
    }
    for v in 0..n {
        ptr[v + 1] += ptr[v];
    }
    let mut adj = vec![0; ptr[n]];
    let mut cursor = ptr[..n].to_vec();
    for &(u, v) in edges {
        adj[cursor[u]] = v;
        adj[cursor[v]] = u;
        cursor[u] += 1;
        cursor[v] += 1;
    }
    let mut end = 0;
    for v in 0..n {
        let start = ptr[v];
        let next = ptr[v + 1];
        adj[start..next].sort_unstable();
        ptr[v] = end;
        let mut last = None;
        for i in start..next {
            let u = adj[i];
            if last != Some(u) {
                adj[end] = u;
                end += 1;
                last = Some(u);
            }
        }
    }
    ptr[n] = end;
    adj.truncate(end);
    (ptr, adj)
}

/// Batagelj–Zaveršnik core decomposition. The returned order and the core
/// number of each vertex refer to the induced subgraph on active vertices.
pub(crate) fn core_order(
    ptr: &[usize],
    adj: &[usize],
    active: &[bool],
    mut tick: impl FnMut(u64) -> bool,
) -> Option<(Vec<usize>, Vec<usize>)> {
    let n = active.len();
    let mut vertices = Vec::new();
    let mut core = vec![0; n];
    let mut bins = vec![0; n];
    for v in (0..n).filter(|&v| active[v]) {
        let neighbours = &adj[ptr[v]..ptr[v + 1]];
        if !tick(1 + neighbours.len() as u64) {
            return None;
        }
        let degree = neighbours.iter().filter(|&&u| active[u]).count();
        core[v] = degree;
        bins[degree] += 1;
        vertices.push(v);
    }
    let mut next = 0;
    for count in &mut bins {
        let start = next;
        next += *count;
        *count = start;
    }
    let mut at = vec![0; n];
    let mut cursor = bins.clone();
    let mut order = vec![0; vertices.len()];
    for v in vertices {
        at[v] = cursor[core[v]];
        order[at[v]] = v;
        cursor[core[v]] += 1;
    }
    for i in 0..order.len() {
        let v = order[i];
        let neighbours = &adj[ptr[v]..ptr[v + 1]];
        if !tick(1 + neighbours.len() as u64) {
            return None;
        }
        for &u in neighbours {
            let d = core[u];
            if d > core[v] {
                let w = order[bins[d]];
                order.swap(at[u], at[w]);
                at.swap(u, w);
                bins[d] += 1;
                core[u] -= 1;
            }
        }
    }
    Some((order, core))
}
