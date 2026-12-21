//! Two-tier fingerprinted compilation, elaboration, and netlist lowering
//! cache for `informal-svlang`.
//!
//! - **Tier 1 (`CompiledDesign`)**: caches the parsed `svlang::Compilation`,
//!   `svlang::Elaborated`, check diagnostics, and `FileDigest`s for every
//!   source file and `` `include `` header touched by `svlang`. Keyed by
//!   [`CompileFingerprint`] (order-preserved `files`, `incdirs`, `defines`,
//!   `top`, `params`, `black_box_modules`) and verified against on-disk SHA-256
//!   digests via [`CompiledDesign::is_fresh`].
//! - **Tier 2 (`CompiledDesign::netlists`)**: interior-mutable
//!   `Mutex<HashMap<LowerKey, Arc<LowerOutcome>>>` caching unmutated
//!   [`svlang::netlist::LowerOutcome`]s produced by
//!   [`svlang::netlist::lower_design`] without re-elaborating.

mod ops;

pub use ops::{
    compile_cached, compile_cached_cancel, design_from_compiled, lower_from_compiled,
    lower_from_compiled_cancel,
};

use crate::types::{Diagnostic, MacroCallSite, Request, SourceSpan};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;
use svlang::netlist::{LowerConfig, LowerOutcome};

/// Thread-local cache activity counters for deterministic delta assertions in
/// parallel test runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of full Tier-1 parse/elaborate compiles on the current thread.
    pub tier1_compiles: usize,
    /// Number of Tier-1 cache hits reused without re-elaborating.
    pub tier1_hits: usize,
    /// Number of Tier-2 netlist lowering runs on the current thread.
    pub tier2_lowers: usize,
    /// Number of Tier-2 cached netlist hits reused without re-lowering.
    pub tier2_hits: usize,
}

impl CacheStats {
    const fn new() -> Self {
        Self {
            tier1_compiles: 0,
            tier1_hits: 0,
            tier2_lowers: 0,
            tier2_hits: 0,
        }
    }
}

thread_local! {
    static CACHE_STATS: Cell<CacheStats> = const { Cell::new(CacheStats::new()) };
}

/// Snapshot the calling thread's cumulative cache statistics.
pub fn cache_stats() -> CacheStats {
    CACHE_STATS.with(Cell::get)
}

pub(super) fn bump_tier1_compile() {
    CACHE_STATS.with(|c| {
        let mut s = c.get();
        s.tier1_compiles += 1;
        c.set(s);
    });
}

pub(super) fn bump_tier1_hit() {
    CACHE_STATS.with(|c| {
        let mut s = c.get();
        s.tier1_hits += 1;
        c.set(s);
    });
}

fn bump_tier2_lower() {
    CACHE_STATS.with(|c| {
        let mut s = c.get();
        s.tier2_lowers += 1;
        c.set(s);
    });
}

fn bump_tier2_hit() {
    CACHE_STATS.with(|c| {
        let mut s = c.get();
        s.tier2_hits += 1;
        c.set(s);
    });
}

fn canonicalize_path(p: &Path) -> PathBuf {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()))
}

/// Computes lowercase hex SHA-256 digest of a file on disk if readable.
pub fn sha256_file_hex(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    Some(hex)
}

/// Content + metadata fingerprint of a single source or `` `include `` file
/// read during compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDigest {
    /// Canonicalized filesystem path of the tracked source or header file.
    pub path: PathBuf,
    /// File size in bytes at compilation time.
    pub len: u64,
    /// Last modification timestamp when available from OS metadata.
    pub mtime: Option<SystemTime>,
    /// Full SHA-256 content hash of the file bytes at compilation time.
    pub sha256: [u8; 32],
}

impl FileDigest {
    /// Verify that the file on disk still exists, has matching byte length, and
    /// hashes to the exact same SHA-256 digest (catching same-length edits with
    /// preserved or coarse `mtime`).
    pub fn is_fresh(&self) -> bool {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return false;
        };
        if meta.len() != self.len {
            return false;
        }
        let Ok(bytes) = std::fs::read(&self.path) else {
            return false;
        };
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        digest == self.sha256
    }
}

pub(super) fn collect_file_digests(trees: &[svlang::Tree]) -> Vec<FileDigest> {
    let mut unique: BTreeMap<PathBuf, &[u8]> = BTreeMap::new();
    for t in trees {
        for (file, src) in t.files.iter().zip(&t.sources) {
            if file.as_os_str().is_empty() || file.to_string_lossy().contains('\0') {
                continue;
            }
            let canon = canonicalize_path(file);
            unique.entry(canon).or_insert_with(|| src.as_bytes());
        }
    }
    unique
        .into_iter()
        .map(|(path, src_bytes)| {
            let (len, mtime, sha256) = match std::fs::metadata(&path) {
                Ok(meta) => {
                    let sha = match std::fs::read(&path) {
                        Ok(disk_bytes) => Sha256::digest(&disk_bytes).into(),
                        Err(_) => Sha256::digest(src_bytes).into(),
                    };
                    (meta.len(), meta.modified().ok(), sha)
                }
                Err(_) => (
                    src_bytes.len() as u64,
                    None,
                    Sha256::digest(src_bytes).into(),
                ),
            };
            FileDigest {
                path,
                len,
                mtime,
                sha256,
            }
        })
        .collect()
}

/// Tier-1 compilation & elaboration fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileFingerprint {
    /// Canonicalized SystemVerilog source file paths in compile order.
    pub files: Vec<PathBuf>,
    /// Canonicalized preprocessor `` `include `` search directories.
    pub incdirs: Vec<PathBuf>,
    /// Canonicalized `-y` library search directories.
    pub library_dirs: Vec<PathBuf>,
    /// Canonicalized `-v` library files.
    pub library_files: Vec<PathBuf>,
    /// File extensions for `-y` library directory lookups (`+libext+`).
    pub library_exts: Vec<String>,
    /// Preprocessor macro definitions `(name, optional_value)`.
    pub defines: Vec<(String, Option<String>)>,
    /// Explicitly requested top-level module name, if any.
    pub top: Option<String>,
    /// Top-level parameter overrides `(name, value_expr)`.
    pub params: Vec<(String, String)>,
    /// Module names treated as black boxes during elaboration.
    pub black_box_modules: Vec<String>,
}

impl CompileFingerprint {
    /// Construct a canonicalized Tier-1 fingerprint from a compilation [`Request`].
    pub fn from_request(req: &Request) -> Self {
        Self {
            files: req.files.iter().map(|p| canonicalize_path(p)).collect(),
            incdirs: req.incdirs.iter().map(|p| canonicalize_path(p)).collect(),
            library_dirs: req
                .library_dirs
                .iter()
                .map(|p| canonicalize_path(p))
                .collect(),
            library_files: req
                .library_files
                .iter()
                .map(|p| canonicalize_path(p))
                .collect(),
            library_exts: req.library_exts.clone(),
            defines: req.defines.clone(),
            top: req.top.clone(),
            params: req.params.clone(),
            black_box_modules: req.black_box_modules.clone(),
        }
    }
}

/// Tier-2 netlist lowering key within a [`CompiledDesign`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LowerKey {
    /// Resolved top module name to lower.
    pub top: Option<String>,
    /// Hierarchical signal paths severed as free cut-point inputs.
    pub cut_points: Vec<String>,
    /// Module definition names black-boxed during lowering.
    pub black_box_modules: Vec<String>,
    /// Specific instance paths black-boxed during lowering.
    pub black_box_instances: Vec<String>,
    /// Maximum word count for blasting memories into per-word registers.
    pub blast_memories_up_to: Option<usize>,
    /// Whether immediate assertions inside `initial` blocks are omitted.
    pub skip_initial_checks: bool,
    /// Whether 4-state `$isunknown` checks lower as constant false (`0`).
    pub isunknown_is_false: bool,
    /// Optional multiplier bit-width threshold above which multipliers are abstracted.
    pub bbox_mul_width: Option<u32>,
    /// Optional array word-count threshold above which arrays are abstracted.
    pub bbox_array_words: Option<usize>,
}

/// Cached compilation, elaboration, diagnostics, file digests, and Tier-2
/// lowered netlists.
pub struct CompiledDesign {
    /// Tier-1 input fingerprint used to validate cache reuse.
    pub fingerprint: CompileFingerprint,
    /// On-disk content digests of all source and `` `include `` files read.
    pub file_digests: Vec<FileDigest>,
    /// Parsed `svlang` syntax trees and preprocessor expansion metadata.
    pub compilation: svlang::Compilation,
    /// Semantic elaboration result produced by `svlang`.
    pub elaborated: svlang::Elaborated,
    /// Normalized compiler errors and warnings with macro attribution.
    pub diagnostics: Vec<Diagnostic>,
    /// `true` iff no `"error"` severity diagnostics were emitted.
    pub check_ok: bool,
    /// Sole inferred top module name when `fingerprint.top` was `None`.
    pub inferred_single_top: Option<String>,
    pub(super) netlists: Mutex<HashMap<LowerKey, Arc<LowerOutcome>>>,
    pub(super) tier2_lowers: AtomicUsize,
    pub(super) tier2_hits: AtomicUsize,
    /// Lazily built hierarchical pin-net structural graph (`OnceLock` preserves `Send + Sync`).
    pub struct_graph: OnceLock<crate::struct_graph::StructuralGraph>,
    pub(super) struct_graph_build_ns: AtomicU64,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CompiledDesign>();
};

impl std::fmt::Debug for CompiledDesign {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cached_netlists = self.netlists.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("CompiledDesign")
            .field("fingerprint", &self.fingerprint)
            .field("file_digests_len", &self.file_digests.len())
            .field("diagnostics_len", &self.diagnostics.len())
            .field("check_ok", &self.check_ok)
            .field("inferred_single_top", &self.inferred_single_top)
            .field("cached_netlists", &cached_netlists)
            .field("tier2_lowers", &self.tier2_lowers())
            .field("tier2_hits", &self.tier2_hits())
            .field("struct_graph_cached", &self.struct_graph.get().is_some())
            .finish()
    }
}

impl CompiledDesign {
    /// Returns `true` if every source and `` `include `` file recorded in
    /// `file_digests` still matches its on-disk length and SHA-256 digest.
    pub fn is_fresh(&self) -> bool {
        self.file_digests.iter().all(FileDigest::is_fresh)
    }

    /// Number of Tier-2 `lower_design` executions performed on this instance.
    pub fn tier2_lowers(&self) -> usize {
        self.tier2_lowers.load(Ordering::Relaxed)
    }

    /// Number of Tier-2 netlist cache hits served by this instance.
    pub fn tier2_hits(&self) -> usize {
        self.tier2_hits.load(Ordering::Relaxed)
    }

    fn instantiated_black_boxes(&self, modules: &[String]) -> Vec<String> {
        let instantiated: HashSet<&str> = self
            .elaborated
            .design
            .instances
            .iter()
            .filter(|i| !i.is_interface || i.parent.is_some())
            .map(|i| i.definition.as_str())
            .collect();
        let mut out: Vec<String> = modules
            .iter()
            .filter(|m| instantiated.contains(m.as_str()))
            .cloned()
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Returns `true` if `req` matches this compiled design's Tier-1 inputs,
    /// accounting for `top: None` -> `inferred_single_top` equivalence and
    /// instantiated-module `black_box_modules` pruning when `self.check_ok`.
    pub fn matches_request(&self, req: &Request) -> bool {
        let req_fp = CompileFingerprint::from_request(req);
        if self.fingerprint.files != req_fp.files
            || self.fingerprint.incdirs != req_fp.incdirs
            || self.fingerprint.library_dirs != req_fp.library_dirs
            || self.fingerprint.library_files != req_fp.library_files
            || self.fingerprint.library_exts != req_fp.library_exts
            || self.fingerprint.defines != req_fp.defines
            || self.fingerprint.params != req_fp.params
        {
            return false;
        }
        let top_ok = self.fingerprint.top == req_fp.top
            || (self.fingerprint.top.is_none()
                && self.check_ok
                && req_fp.top.is_some()
                && req_fp.top == self.inferred_single_top);
        if !top_ok {
            return false;
        }
        if self.check_ok {
            self.instantiated_black_boxes(&self.fingerprint.black_box_modules)
                == self.instantiated_black_boxes(&req_fp.black_box_modules)
        } else {
            self.fingerprint.black_box_modules == req_fp.black_box_modules
        }
    }

    /// Lower or fetch the unmutated [`LowerOutcome`] for `key`.
    pub fn lower_netlist_cached(&self, key: &LowerKey) -> Arc<LowerOutcome> {
        let mut guard = self.netlists.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.get(key) {
            self.tier2_hits.fetch_add(1, Ordering::Relaxed);
            bump_tier2_hit();
            return Arc::clone(hit);
        }

        let config = LowerConfig {
            top: key.top.clone(),
            blast_memories_up_to: key.blast_memories_up_to,
            cut_points: key.cut_points.clone(),
            black_box_modules: key.black_box_modules.clone(),
            black_box_instances: key.black_box_instances.clone(),
            skip_initial_checks: key.skip_initial_checks,
            isunknown_is_false: key.isunknown_is_false,
            bbox_mul_width: key.bbox_mul_width,
            bbox_array_words: key.bbox_array_words,
            ..LowerConfig::default()
        };
        let outcome = Arc::new(svlang::netlist::lower_design(
            self.compilation.trees(),
            &self.elaborated.design,
            &config,
        ));
        self.tier2_lowers.fetch_add(1, Ordering::Relaxed);
        bump_tier2_lower();
        guard.insert(key.clone(), Arc::clone(&outcome));
        outcome
    }

    /// Lazily build or return the cached hierarchical [`crate::struct_graph::StructuralGraph`].
    pub fn struct_graph(&self) -> &crate::struct_graph::StructuralGraph {
        self.struct_graph.get_or_init(|| {
            let t0 = std::time::Instant::now();
            let top = self
                .fingerprint
                .top
                .as_deref()
                .or(self.inferred_single_top.as_deref());
            let g = crate::struct_graph::StructuralGraph::build(
                self.compilation.trees(),
                &self.elaborated.design,
                top,
            );
            self.struct_graph_build_ns
                .store(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
            g
        })
    }

    /// Time taken to build `struct_graph` on first initialization (ms).
    pub fn struct_graph_build_ms(&self) -> f64 {
        let _ = self.struct_graph();
        self.struct_graph_build_ns.load(Ordering::Relaxed) as f64 / 1_000_000.0
    }

    /// Top-level preprocessor macro invocations overlapping `[first_line, last_line]`
    /// in `file`.
    pub fn macro_calls_in_file(
        &self,
        file: &str,
        first_line: u32,
        last_line: u32,
    ) -> Vec<MacroCallSite> {
        crate::macro_attr::macro_calls_in_file(
            self.compilation.trees(),
            file,
            first_line,
            last_line,
        )
    }

    /// Resolve macro call-site attribution for an RTL signal (`top.u0.q` or `q`)
    /// when its driver, sequential element, or declaration came from a macro expansion.
    pub fn macro_call_for_signal(&self, signal: &str) -> Option<MacroCallSite> {
        let top = self
            .fingerprint
            .top
            .as_deref()
            .or(self.inferred_single_top.as_deref())
            .unwrap_or_default();
        let qualified = if top.is_empty() || signal.starts_with(&format!("{top}.")) {
            signal.to_string()
        } else {
            format!("{top}.{signal}")
        };
        let matches_sig = |full_path: &str| full_path == signal || full_path == qualified;
        let leaf = signal.rsplit('.').next();
        let trees = self.compilation.trees();

        let sg = self.struct_graph();
        for cell in &sg.cells {
            for seq in cell.flops.iter().chain(&cell.latches) {
                if matches_sig(&seq.full_path) && seq.loc.expansion.is_some() {
                    if let Some(mc) =
                        crate::macro_attr::resolve_loc_macro_call(trees, &sg.files, seq.loc, leaf)
                    {
                        return Some(mc);
                    }
                }
            }
        }
        for net in &sg.nets {
            if !matches_sig(&net.full_path) {
                continue;
            }
            for drv in &net.drivers {
                if drv.loc.expansion.is_some() {
                    if let Some(mc) =
                        crate::macro_attr::resolve_loc_macro_call(trees, &sg.files, drv.loc, leaf)
                    {
                        return Some(mc);
                    }
                }
            }
            if net.loc.expansion.is_some() {
                if let Some(mc) =
                    crate::macro_attr::resolve_loc_macro_call(trees, &sg.files, net.loc, leaf)
                {
                    return Some(mc);
                }
            }
        }
        for sym in &self.elaborated.design.symbols {
            if matches_sig(&sym.full_path) && sym.loc.expansion.is_some() {
                if let Some(mc) = crate::macro_attr::resolve_loc_macro_call(
                    trees,
                    &self.elaborated.design.files,
                    sym.loc,
                    leaf,
                ) {
                    return Some(mc);
                }
            }
        }
        None
    }

    /// Resolve the CST declaration [`SourceSpan`] of an elaborated signal.
    pub fn node_span_for_signal(&self, signal: &str) -> Option<SourceSpan> {
        let top = self
            .fingerprint
            .top
            .as_deref()
            .or(self.inferred_single_top.as_deref())
            .unwrap_or_default();
        let qualified = if top.is_empty() || signal.starts_with(&format!("{top}.")) {
            signal.to_string()
        } else {
            format!("{top}.{signal}")
        };
        let sym = self
            .elaborated
            .design
            .symbols
            .iter()
            .find(|s| s.full_path == signal || s.full_path == qualified)?;
        let (tree_ix, node) = sym.decl_node;
        let tree = self.compilation.trees().get(tree_ix)?;
        let mut loc = svlang::Locator::new(self.elaborated.design.files.clone());
        let sv_span = loc.node_span(tree_ix, tree, node);
        crate::macro_attr::convert_sv_span(loc.files(), sv_span)
    }
}
