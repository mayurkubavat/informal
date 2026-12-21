//! Engine registration, alias filtering, and Btor2 loading helpers.

use anyhow::{bail, Context};
use informal_engine::Engine;
use std::path::Path;
use std::sync::Arc;

/// Return the engines built into this binary; when `isolate` is `true`, each
/// engine is wrapped to run in a child process (`informal_engines_ext::isolated`).
pub fn in_house(isolate: bool) -> anyhow::Result<Vec<Arc<dyn Engine>>> {
    let mut engines = informal_bmc::engines();
    engines.extend(informal_liveness::engines());
    engines.extend(informal_bdd::engines());
    engines.extend(informal_imc::engines());
    engines.extend(informal_car::engines());
    engines.extend(informal_ic3::engines());
    engines.extend(informal_swarm::engines());
    engines.extend(informal_bitwuzla::engines());
    if !isolate {
        return Ok(engines);
    }
    let exe = std::env::current_exe().context("finding this binary for --isolate")?;
    Ok(informal_engines_ext::isolated::wrap(engines, &exe))
}

/// Return experimental next-generation engines available via explicit `--only`.
pub fn nextgen_engines() -> Vec<Arc<dyn Engine>> {
    let mut engines = informal_orbit::engines();
    engines.extend(informal_split::engines());
    engines.extend(informal_phase::engines());
    engines.extend(informal_polysec::engines());
    engines.extend(informal_swarm::nextgen_engines());
    engines
}

/// Normalize bare paper/CLI engine aliases (`ic3`, `bmc`, `kind`, ...) to the
/// canonical registered engine name when matching `--only`.
pub fn engine_matches_filter(engine_name: &str, filter: &str) -> bool {
    if engine_name == filter {
        return true;
    }
    let canonical = match filter {
        "bmc" => "informal-bmc",
        "bmc-s10" => "informal-bmc-10",
        "bmc-s65" => "informal-bmc-65",
        "kind" => "informal-kind",
        "kind-inv" => "informal-kind-ic3",
        "ic3" => "informal-ic3",
        "ic3-mt" => "informal-ic3-mt",
        "gla" => "informal-gla",
        "ic3-inn" => "informal-ic3-inn",
        "imc" => "informal-imc",
        "fcar" => "informal-car",
        "bcar" => "informal-bcar",
        "bdd" => "informal-bdd",
        "klive" => "informal-klive",
        "rlive" => "informal-rlive",
        "swarm" => "informal-swarm",
        "wbmc" => "informal-wbmc",
        "wkind" => "informal-wkind",
        "ic3sa" => "informal-ic3sa",
        _ => return false,
    };
    engine_name == canonical
}

/// Load external engines from `path` (or embedded defaults), extend with
/// in-house engines, and filter by `only` when non-empty.
pub fn load_engines(
    path: Option<&Path>,
    only: &[String],
    isolate: bool,
) -> anyhow::Result<Vec<Arc<dyn Engine>>> {
    let mut engines = informal_engines_ext::load_or_default(path)?;
    engines.extend(in_house(isolate)?);
    if !only.is_empty() {
        engines.extend(nextgen_engines());
        engines.retain(|e| only.iter().any(|n| engine_matches_filter(e.name(), n)));
        if engines.is_empty() {
            bail!(
                "none of {only:?} is defined in {}",
                path.map_or_else(
                    || "built-in engines.toml".to_string(),
                    |p| p.display().to_string()
                )
            );
        }
    }
    Ok(engines)
}

/// Read and parse a Btor2 model from disk.
pub fn read_btor2(path: &Path) -> anyhow::Result<informal_ir::Model> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(informal_ir::parse(&text)?)
}
