//! Per-family allocation of the root separator's exact arithmetic budget.

pub(crate) const FAMILIES: [&str; 8] = [
    "gmi",
    "mir",
    "path",
    "flow_cover",
    "mixed_cover",
    "single_row_cover",
    "source_binary_cover",
    "aggregated_cover",
];
pub(crate) const STAGE4: [&str; 2] = ["source_binary_cover", "aggregated_cover"];

// Keep the directed gate proof and binary complements in a two-valued
// domain even when the caller requests an atypically wide residual allowance.
pub(crate) const STAGE4_FEASIBILITY_LIMIT: f64 = 0.5;

pub(crate) type Work = [u64; FAMILIES.len()];
