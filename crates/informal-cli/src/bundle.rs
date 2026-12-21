//! Zero-FFI reader for compiled `svlang-informal-bundle/v1` formal artifact bundles.
//!
//! Produced by `svlang-cpp formal-bundle` or `sv++ kdb-dump --bundle <dir>`:
//!   - `manifest.json`      (`schema: "svlang-informal-bundle/v1"`, top, stats, paths)
//!   - `design.btor2`       (word-level BTOR2 transition system + safety properties)
//!   - `design.aag`         (bit-level ASCII AIGER)
//!   - `design.svkdb`       (FNV-1a checksummed `.svkdb` v1 snapshot for `sv++ replay-cex`)
//!   - `power_intent.json`  (optional IEEE 1801-2024 UPF 3.1 power intent summary)

use anyhow::{bail, Context, Result};
use std::path::{Component, Path, PathBuf};

/// Expected `schema` field value for v1 formal artifact bundles.
pub const BUNDLE_SCHEMA_V1: &str = "svlang-informal-bundle/v1";

/// Parsed manifest and resolved artifact paths for a compiled formal bundle.
#[derive(Debug, Clone)]
pub struct CompiledBundle {
    /// Root directory containing `manifest.json` and bundle artifacts.
    pub dir: PathBuf,
    /// Schema identifier string from `manifest.json`.
    pub schema: String,
    /// Producer tool identifier string from `manifest.json`.
    pub producer: String,
    /// Elaborated top module name.
    pub top: String,
    /// Resolved path to the word-level Btor2 transition system.
    pub btor2_path: PathBuf,
    /// Optional resolved path to the bit-level AIGER model.
    pub aiger_path: Option<PathBuf>,
    /// Optional resolved path to the `.svkdb` snapshot.
    pub svkdb_path: Option<PathBuf>,
    /// Optional parsed `power_intent.json` summary.
    pub power_intent: Option<serde_json::Value>,
    /// Bundle model statistics object from `manifest.json`.
    pub stats: serde_json::Value,
}

fn safe_bundle_member(dir: &Path, rel: &str, field: &str) -> Result<PathBuf> {
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("bundle manifest field '{field}' must be a safe relative path (got '{rel}')");
    }
    Ok(dir.join(p))
}

/// Loads and validates a `svlang-informal-bundle/v1` directory (or `manifest.json` file).
pub fn load_bundle(path: &Path) -> Result<CompiledBundle> {
    let (dir, manifest_path) = if path.is_dir() {
        (path.to_path_buf(), path.join("manifest.json"))
    } else if path.file_name().and_then(|s| s.to_str()) == Some("manifest.json") {
        let d = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (d, path.to_path_buf())
    } else {
        bail!(
            "'{}' is neither a bundle directory nor a manifest.json file",
            path.display()
        );
    };

    let raw = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading bundle manifest {}", manifest_path.display()))?;
    let val: serde_json::Value = serde_json::from_str(&raw)
        .with_context(|| format!("parsing JSON in {}", manifest_path.display()))?;

    let schema = val
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .context("bundle manifest missing string field 'schema'")?;
    if schema != BUNDLE_SCHEMA_V1 {
        bail!(
            "unsupported bundle schema '{}' (expected '{}')",
            schema,
            BUNDLE_SCHEMA_V1
        );
    }

    let producer = val
        .get("producer")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let top = val
        .get("top")
        .and_then(serde_json::Value::as_str)
        .context("bundle manifest missing string field 'top'")?
        .to_string();

    let btor2_rel = val
        .get("btor2")
        .and_then(serde_json::Value::as_str)
        .context("bundle manifest missing string field 'btor2'")?;
    let btor2_path = safe_bundle_member(&dir, btor2_rel, "btor2")?;
    if !btor2_path.is_file() {
        bail!(
            "bundle BTOR2 artifact '{}' does not exist",
            btor2_path.display()
        );
    }

    let aiger_path = match val.get("aiger").and_then(serde_json::Value::as_str) {
        Some(rel) => {
            let p = safe_bundle_member(&dir, rel, "aiger")?;
            p.is_file().then_some(p)
        }
        None => None,
    };

    let svkdb_path = match val.get("svkdb").and_then(serde_json::Value::as_str) {
        Some(rel) => {
            let p = safe_bundle_member(&dir, rel, "svkdb")?;
            p.is_file().then_some(p)
        }
        None => None,
    };

    let has_power = val
        .get("has_power_intent")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let power_intent = if has_power {
        let p = dir.join("power_intent.json");
        if p.is_file() {
            let txt =
                std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
            let pj: serde_json::Value =
                serde_json::from_str(&txt).with_context(|| format!("parsing {}", p.display()))?;
            Some(pj)
        } else {
            None
        }
    } else {
        None
    };

    let stats = val
        .get("stats")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));

    Ok(CompiledBundle {
        dir,
        schema: schema.to_string(),
        producer,
        top,
        btor2_path,
        aiger_path,
        svkdb_path,
        power_intent,
        stats,
    })
}

/// If `path` is a compiled formal bundle directory or `manifest.json`, loads it and returns
/// `(bundle.btor2_path, Some(bundle))`; otherwise returns `(path.to_path_buf(), None)`.
pub fn resolve_model_or_bundle(path: &Path) -> Result<(PathBuf, Option<CompiledBundle>)> {
    if path.is_dir() || path.file_name().and_then(|s| s.to_str()) == Some("manifest.json") {
        let b = load_bundle(path)?;
        let model = b.btor2_path.clone();
        Ok((model, Some(b)))
    } else {
        Ok((path.to_path_buf(), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_valid_svlang_bundle_and_power_intent() {
        let dir = std::env::temp_dir().join(format!("informal-bundle-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("design.btor2"),
            "1 sort bitvec 1\n2 input 1 a\n3 bad 2\n",
        )
        .unwrap();
        std::fs::write(dir.join("design.aag"), "aag 1 1 0 0 0 1\n2\n2\n").unwrap();
        std::fs::write(
            dir.join("power_intent.json"),
            r#"{"upf_version":"3.1","domains":[{"name":"PD_TOP"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{
  "schema": "svlang-informal-bundle/v1",
  "producer": "svlang/c++ 0.6.2",
  "top": "tiny_top",
  "btor2": "design.btor2",
  "aiger": "design.aag",
  "svkdb": "design.svkdb",
  "has_power_intent": true,
  "stats": {"values": 3, "states": 0, "memories": 0, "ports": 1, "checks": 1}
}"#,
        )
        .unwrap();

        let (model_path, bundle) = resolve_model_or_bundle(&dir).unwrap();
        assert_eq!(model_path, dir.join("design.btor2"));
        let b = bundle.expect("expected CompiledBundle");
        assert_eq!(b.top, "tiny_top");
        assert_eq!(b.schema, BUNDLE_SCHEMA_V1);
        assert!(b.aiger_path.is_some());
        assert!(b.power_intent.is_some());
        assert_eq!(b.stats["checks"], 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_path_traversal_in_manifest() {
        let dir =
            std::env::temp_dir().join(format!("informal-bundle-traversal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{
  "schema": "svlang-informal-bundle/v1",
  "top": "evil",
  "btor2": "../escape.btor2"
}"#,
        )
        .unwrap();

        let err = load_bundle(&dir).unwrap_err();
        assert!(err.to_string().contains("safe relative path"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
