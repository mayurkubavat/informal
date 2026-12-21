//! Cross-revision symbol remapping and Houdini maximal-inductive-subset filtering.

use crate::format::SvInvariant;
use informal_aig::{neg, var, Aig, Lit};
use informal_bmc::certify;
use informal_bmc::ic3::Cube;
use informal_bmc::invariant::houdini;
use informal_engine::RunContext;
use informal_sat::Sat;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Result of mapping path-keyed cubes onto a modified [`Aig`].
#[derive(Debug, Clone)]
pub struct RemapResult {
    /// Cubes whose signals all resolved to latches in the target [`Aig`].
    pub mapped_cubes: Vec<Cube>,
    /// Number of stored cubes dropped because at least one signal was absent or empty.
    pub dropped_missing_signal: usize,
}

/// Statistics describing how much of a prior invariant survived an RTL commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepairStats {
    /// Total cubes stored in the input [`SvInvariant`].
    pub total_stored: usize,
    /// Cubes successfully remapped onto latches of the edited [`Aig`].
    pub mapped: usize,
    /// Stored cubes dropped because a referenced latch signal no longer exists.
    pub dropped_missing_signal: usize,
    /// Remapped cubes retained in the maximal inductive subset.
    pub retained_inductive: usize,
    /// Fraction of stored cubes that remained inductive on the edited RTL (`0.0..=1.0`).
    pub retention_ratio: f64,
    /// True if the retained inductive subset already proves safety on the edited AIG.
    pub closed_immediately: bool,
}

/// Output of [`repair_invariant`].
#[derive(Debug, Clone)]
pub struct RepairOutcome {
    /// Maximal inductive subset of mapped cubes (ready for `Ic3::assume_invariant`).
    pub retained_cubes: Vec<Cube>,
    /// Retention and immediate-closure telemetry for the repair run.
    pub stats: RepairStats,
}

/// Map canonical path-keyed cubes in `inv` onto the latch literals of `g_new`.
pub fn remap_to_aig(inv: &SvInvariant, g_new: &Aig) -> RemapResult {
    let mut name_to_latch_lit: HashMap<&str, Lit> = HashMap::new();
    for l in &g_new.latches {
        if let Some(name) = g_new.names.get(&var(l.lit)) {
            name_to_latch_lit.insert(name.as_str(), l.lit);
        }
    }

    let mut mapped_cubes = Vec::with_capacity(inv.cubes.len());
    let mut dropped_missing_signal = 0usize;

    for pcube in &inv.cubes {
        let mut cube = Vec::with_capacity(pcube.len());
        let mut ok = true;
        for pl in pcube {
            if let Some(&pos_lit) = name_to_latch_lit.get(pl.signal.as_str()) {
                cube.push(if pl.negated { neg(pos_lit) } else { pos_lit });
            } else {
                ok = false;
                break;
            }
        }
        if ok && !cube.is_empty() {
            cube.sort_unstable();
            mapped_cubes.push(cube);
        } else {
            dropped_missing_signal += 1;
        }
    }

    mapped_cubes.sort();
    mapped_cubes.dedup();
    RemapResult {
        mapped_cubes,
        dropped_missing_signal,
    }
}

/// Remap `inv` onto edited design `g_new`, run Houdini to extract the maximal
/// inductive subset $C^*$, and test whether $C^*$ already closes the property via TCB check.
pub fn repair_invariant(
    inv: &SvInvariant,
    g_new: &Aig,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    ctx: &RunContext,
) -> RepairOutcome {
    let total_stored = inv.cubes.len();
    let remap = remap_to_aig(inv, g_new);
    let mapped = remap.mapped_cubes.len();

    let retained_cubes = if remap.mapped_cubes.is_empty() {
        Vec::new()
    } else {
        houdini(g_new, remap.mapped_cubes, || make_sat(), ctx).unwrap_or_default()
    };

    let retained_inductive = retained_cubes.len();
    let clauses: Vec<certify::Clause> = retained_cubes
        .iter()
        .map(|c| c.iter().map(|&l| neg(l)).collect())
        .collect();
    let closed_immediately =
        !clauses.is_empty() && certify::check(g_new, &clauses, make_sat).is_ok();

    let retention_ratio = if total_stored == 0 {
        0.0
    } else {
        retained_inductive as f64 / total_stored as f64
    };

    RepairOutcome {
        retained_cubes,
        stats: RepairStats {
            total_stored,
            mapped,
            dropped_missing_signal: remap.dropped_missing_signal,
            retained_inductive,
            retention_ratio,
            closed_immediately,
        },
    }
}
