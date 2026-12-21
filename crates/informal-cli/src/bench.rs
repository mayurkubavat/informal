//! Benchmark runner subcommand (`informal bench`) and JSONL database helpers.

use crate::engines;
use anyhow::{bail, Context};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Options for `informal bench`.
pub struct BenchOpts {
    /// Directory containing `.btor2`/`.aig`/`.aag` benchmark models.
    pub dir: PathBuf,
    /// Optional engine configuration TOML path.
    pub engines: Option<PathBuf>,
    /// Per-model timeout in seconds.
    pub timeout: u64,
    /// Run each engine individually instead of in portfolio mode.
    pub each: bool,
    /// Path to the append-only JSONL run database.
    pub db: PathBuf,
    /// Optional filter list of engine names or aliases.
    pub only: Vec<String>,
    /// Number of models checked concurrently.
    pub jobs: usize,
    /// Whether to isolate in-house engines in child processes.
    pub isolate: bool,
}

/// Ensure the parent directory of `path` exists, skipping empty parents
/// returned by [`Path::parent`] for bare filenames such as `results.jsonl`.
pub fn ensure_parent_dir(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating directory {}", parent.display()))?;
    }
    Ok(())
}

/// Open a benchmark database file in append mode, creating any non-empty parent
/// directory first.
pub fn open_db_append(db: &Path) -> anyhow::Result<std::fs::File> {
    ensure_parent_dir(db)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(db)
        .with_context(|| format!("opening {}", db.display()))
}

/// Execute `informal bench` over all collected models and print PAR-2 scores.
pub fn run_bench(opts: BenchOpts) -> anyhow::Result<()> {
    let loaded = engines::load_engines(opts.engines.as_deref(), &opts.only, opts.isolate)?;
    let models = informal_bench::collect_models(&opts.dir)?;
    if models.is_empty() {
        bail!("no .btor2/.aig/.aag models under {}", opts.dir.display());
    }
    let mut file = open_db_append(&opts.db)?;
    // On a memout, record the runs in flight before exiting.
    let memout_db = opts.db.clone();
    informal_engine::memory::on_memout(move || {
        let _ = informal_bench::write_memouts(&memout_db);
    });
    let mode = if opts.each {
        informal_bench::Mode::EachEngine
    } else {
        informal_bench::Mode::Portfolio
    };
    eprintln!(
        "{} models, {} engines, {}s timeout, {} jobs -> {}",
        models.len(),
        loaded.len(),
        opts.timeout,
        opts.jobs,
        opts.db.display()
    );
    let recs = informal_bench::run_selected(
        &models,
        &loaded,
        Duration::from_secs(opts.timeout),
        mode,
        opts.jobs,
        !opts.only.is_empty(),
        &mut file,
        |r| {
            eprintln!(
                "  {:<14} {:<8} {:>8} ms  {}",
                r.engine, r.verdict, r.wall_ms, r.model
            );
        },
    )?;
    println!(
        "{:<14} {:>5} {:>5} {:>7} {:>7} {:>5} {:>10}",
        "engine", "runs", "safe", "unsafe", "unknown", "error", "PAR-2 (s)"
    );
    for (name, s) in informal_bench::score(&recs) {
        println!(
            "{name:<14} {:>5} {:>5} {:>7} {:>7} {:>5} {:>10.1}",
            s.runs, s.safe, s.unsafe_, s.unknown, s.error, s.par2_s
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn ensure_parent_dir_handles_bare_filename() {
        // Path::new("results.jsonl").parent() is Some("") — must not fail.
        ensure_parent_dir(Path::new("results.jsonl")).unwrap();
        ensure_parent_dir(Path::new("")).unwrap();
    }

    #[test]
    fn open_db_append_creates_nested_parent_and_appends() {
        let base = std::env::temp_dir().join(format!("informal-bench-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let db = base.join("nested/sub/results.jsonl");
        {
            let mut f = open_db_append(&db).unwrap();
            writeln!(f, "{{\"run\":1}}").unwrap();
        }
        {
            let mut f = open_db_append(&db).unwrap();
            writeln!(f, "{{\"run\":2}}").unwrap();
        }
        let body = std::fs::read_to_string(&db).unwrap();
        assert_eq!(body, "{\"run\":1}\n{\"run\":2}\n");
        let _ = std::fs::remove_dir_all(&base);
    }
}
