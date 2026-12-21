//! Group orbit projection and canonical representative computation for IC3 cubes.

use crate::automorphism::AigPermutation;
use informal_bmc::ic3::Cube;
use std::collections::{BTreeSet, VecDeque};

/// Projects blocked-state cubes across verified AIG automorphism generators $G$.
#[derive(Debug, Clone)]
pub struct OrbitProjector {
    generators: Vec<AigPermutation>,
    max_orbit_size: usize,
}

impl OrbitProjector {
    /// Construct an orbit projector over verified `generators`, capping each
    /// single cube's expanded orbit at `max_orbit_size.max(1)`.
    pub fn new(generators: Vec<AigPermutation>, max_orbit_size: usize) -> Self {
        Self {
            generators,
            max_orbit_size: max_orbit_size.max(1),
        }
    }

    /// Return the verified automorphism generators held by this projector.
    pub fn generators(&self) -> &[AigPermutation] {
        &self.generators
    }

    /// Returns `true` when no non-trivial symmetry generators were verified.
    pub fn is_trivial(&self) -> bool {
        self.generators.is_empty()
    }

    /// Apply a single generator `g` to `cube`, returning a canonically sorted cube.
    pub fn apply(g: &AigPermutation, cube: &Cube) -> Cube {
        let mut out: Cube = cube.iter().map(|&lit| g.map_lit(lit)).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Compute the orbit `{\sigma(cube) | \sigma \in G}` via BFS over generators,
    /// capped at `self.max_orbit_size` cubes.
    pub fn orbit_of(&self, cube: &Cube) -> Vec<Cube> {
        let mut start = cube.clone();
        start.sort_unstable();
        start.dedup();

        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::new();
        seen.insert(start.clone());
        queue.push_back(start);

        while let Some(cur) = queue.pop_front() {
            if seen.len() >= self.max_orbit_size {
                break;
            }
            for gen in &self.generators {
                let next = Self::apply(gen, &cur);
                if seen.len() >= self.max_orbit_size {
                    break;
                }
                if seen.insert(next.clone()) {
                    queue.push_back(next);
                }
            }
        }
        seen.into_iter().collect()
    }

    /// Compute the canonical (lexicographically smallest) representative in the orbit of `cube`.
    pub fn canonical_rep(&self, cube: &Cube) -> Cube {
        self.orbit_of(cube)
            .into_iter()
            .next()
            .unwrap_or_else(|| cube.clone())
    }

    /// Expand every cube in `cubes` into its full verified orbit (deduplicated).
    pub fn project_all(&self, cubes: &[Cube]) -> Vec<Cube> {
        let mut out = BTreeSet::new();
        for c in cubes {
            for img in self.orbit_of(c) {
                out.insert(img);
            }
        }
        out.into_iter().collect()
    }
}
