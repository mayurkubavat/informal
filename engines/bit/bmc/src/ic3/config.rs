//! Configuration, sharing mode, and core type aliases for IC3 / PDR.

use informal_aig::Lit;

/// How an IC3 worker imports lemmas from a shared [`super::LemmaPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Import {
    /// Each lemma is re-checked against this worker's frames and added at the
    /// highest level where it holds.
    Checked,
    /// Like [`Import::Checked`], and lemmas clamped to our frontier are raised
    /// (with a check) when the frontier grows; counts failures to validate
    /// [`Import::Unchecked`].
    Validate,
    /// Lemmas are adopted at their level without a query, and raised when our
    /// frontier grows so our frames always hold the pool's prefix.
    Unchecked,
    /// Only the publishers' standing invariants are adopted (without a query).
    Core,
    /// Nothing is imported from the pool.
    Off,
}

/// Strategy and heuristic configuration for one IC3 worker.
///
/// Portfolio workers in `Ic3Mt` vary these knobs for complementary search
/// behavior. [`Default::default`] reads optional `INFORMAL_IC3_*` environment
/// overrides.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Maximum number of counterexamples to generalization (CTGs) blocked per
    /// literal drop attempt.
    pub max_ctgs: usize,
    /// Maximum recursion depth for CTG blocking during MIC generalization.
    pub max_ctg_depth: usize,
    /// Total recursive blocking steps allowed per CTG (`1` = single-step CTG,
    /// `> 1` = recursive EXCTG blocking across lower frames).
    pub ctg_limit: usize,
    /// Try dropping literals from the highest variable index down.
    pub reverse_drop: bool,
    /// Maximum counterexamples to propagation (CTPs) blocked per lemma push.
    pub max_ctps: usize,
    /// Close each SAT query's decision domain over active frame lemmas.
    pub lemma_domain: bool,
    /// Try dropping literals that occur least in recent lemmas first (IC3ref /
    /// rIC3 ordering) instead of by variable index.
    pub activity_order: bool,
    /// H19: skip a literal whose last `drop_skip` drop attempts all failed,
    /// retrying it every 16th opportunity (`0` tries every drop).
    pub drop_skip: u32,
    /// Parent-lemma MIC (Xia et al., CAV'23): start from the smallest lemma at
    /// level `i - 1` covering the cube and test its literals last.
    pub parent_lemma: bool,
    /// H12: before generalizing an obligation at level `i`, try promoting a
    /// covering lemma from a lower frame.
    pub promote: bool,
    /// H13: synthesize derived OR-predicates for lemma groups that differ in
    /// one literal (single-solver layout only; reserves auxiliary SAT variables
    /// at construction).
    pub derive: bool,
    /// How lemmas published by sibling workers are imported.
    pub import: Import,
    /// Run Houdini every `houdini_every` frames (`0` disables periodic runs)
    /// to move the mutually inductive subset to the standing invariant.
    pub houdini_every: usize,
    /// H2b: run Houdini whenever frame lemma count doubles since the last run
    /// (with at least 100 lemmas).
    pub houdini_grow: bool,
    /// DynAMic: order MIC literal drops by per-literal drop-failure EMA
    /// (lowest failure rate first).
    pub dynamic_order: bool,
    /// EXCTG: on a failed drop, try single-literal replacement against an
    /// existing sibling lemma at the same frame.
    pub exctg: bool,
    /// Stall-aware propagation: once a frame already kept a lemma (cannot
    /// empty this round) and 48 consecutive pushes fail, defer tail pushes.
    pub stall_push: bool,
    /// Parent-lemma CTP prediction: selectively push parent-derived and short
    /// frontier lemmas via CTP, trying parent-lemma promotion first.
    pub parent_ctp: bool,
    /// CTI-seeded 1-/2-literal invariant mining fed into periodic Houdini.
    pub cti_mine: bool,
    /// DynAMic adaptive CTG budget: scale `(max_ctgs, max_ctg_depth,
    /// ctg_limit)` from each proof-obligation branch's recurrence activity.
    pub dynamic_ctg: bool,
    /// Hypothesis H3: when a push at level `i >= 2` fails on a predecessor `p`
    /// covered by a lemma `l_low` at `i - 1`, try promoting `l_low` to `i` and
    /// running a bounded local-cone micro-Houdini over `{c, l_low, ...}`.
    pub coupled_push: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            max_ctgs: std::env::var("INFORMAL_IC3_CTGS")
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(3),
            max_ctg_depth: std::env::var("INFORMAL_IC3_CTG_DEPTH")
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(1),
            ctg_limit: std::env::var("INFORMAL_IC3_CTG_LIMIT")
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(1),
            reverse_drop: false,
            // Off: on the HWMCC'24 sample CTP lost more models than it
            // won (frames converge later); one informal-ic3-mt worker uses it.
            max_ctps: 0,
            lemma_domain: std::env::var_os("INFORMAL_IC3_LEMMA_DOMAIN").is_some(),
            // Off by default: on the 75-model set it lost more models than
            // it won; parent-lemma alone does better (INFORMAL_IC3_ACTIVITY on).
            activity_order: std::env::var_os("INFORMAL_IC3_ACTIVITY").is_some(),
            drop_skip: std::env::var("INFORMAL_IC3_DROPSKIP")
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0),
            // Off by default: on 75 models it traded 3 models for 2 and
            // was slower; two informal-ic3-mt workers use it for diversity.
            parent_lemma: std::env::var_os("INFORMAL_IC3_PARENT").is_some(),
            promote: std::env::var("INFORMAL_IC3_PROMOTE").is_ok_and(|x| x != "0"),
            derive: std::env::var("INFORMAL_IC3_DERIVE").is_ok_and(|x| x != "0"),
            import: match std::env::var("INFORMAL_IC3_IMPORT").as_deref() {
                Ok("unchecked") => Import::Unchecked,
                Ok("validate") => Import::Validate,
                Ok("core") => Import::Core,
                Ok("off") => Import::Off,
                _ => Import::Checked,
            },
            houdini_every: std::env::var("INFORMAL_IC3_HOUDINI")
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0),
            houdini_grow: std::env::var("INFORMAL_IC3_HOUDINI").is_ok_and(|x| x == "grow"),
            dynamic_order: std::env::var_os("INFORMAL_IC3_DYNAMIC").is_some(),
            exctg: std::env::var_os("INFORMAL_IC3_EXCTG").is_some(),
            stall_push: std::env::var_os("INFORMAL_IC3_STALL_PUSH").is_some(),
            parent_ctp: std::env::var_os("INFORMAL_IC3_PARENT_CTP").is_some(),
            cti_mine: std::env::var_os("INFORMAL_IC3_CTI_MINE").is_some(),
            dynamic_ctg: std::env::var_os("INFORMAL_IC3_DYNAMIC_CTG").is_some(),
            coupled_push: std::env::var_os("INFORMAL_IC3_COUPLED").is_some(),
        }
    }
}

/// A sorted cube (conjunction) over latch literals (AIG literals).
pub type Cube = Vec<Lit>;

/// Shared prefix of a lemma group and, per member, its frame index and unique
/// differing literal (used by H13 predicate derivation).
pub(super) type LemmaGroup = (Vec<Lit>, Vec<(usize, Lit)>);

/// Maximum number of derived OR-predicates one IC3 worker may allocate (H13).
pub(super) const AUX_MAX: usize = 4096;
