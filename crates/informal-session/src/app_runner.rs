//! Unified staged-wave Formal App target runner.
//!
//! Routes all Formal App checks (`sec`, `xprop`, `spv`, `cov/unr`, `lp/formal`)
//! through [`informal_engine::selector::plan_for_model`] +
//! [`informal_engine::portfolio::run_scheduled`] with shared cooperative
//! [`LemmaHub`], namespaced content-addressed proof caching, and optional
//! external certificate export.

use crate::cache;
use crate::session::Session;
use informal_engine::portfolio::{self, PortfolioOutcome};
use informal_engine::{
    Certificate, CheckRequest, Effort, Engine, EngineKind, LemmaHub, ModelFormat, Verdict,
};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// Execution options for [`run_app_target`].
pub struct AppRunOpts<'a> {
    /// Active engine portfolio available for scheduling.
    pub engines: &'a [Arc<dyn Engine>],
    /// Whether the user supplied an explicit engine filter.
    pub explicit_filter: bool,
    /// Per-target timeout budget.
    pub timeout: Duration,
    /// Solver effort profile.
    pub effort: Effort,
    /// Optional bounded-model-checking depth cap.
    pub max_depth: Option<u32>,
    /// Optional cooperative [`LemmaHub`] shared across engines.
    pub lemma_hub: Option<Arc<LemmaHub>>,
    /// Optional proof-cache namespace tag (e.g. `"sec"`, `"spv"`, `"lp_formal"`).
    pub cache_tag: Option<&'a str>,
    /// Optional label used when exporting proof certificates.
    pub cert_label: Option<&'a str>,
    /// Require the winning engine to produce a checkable proof certificate.
    pub require_cert: bool,
}

/// Outcome returned by [`run_app_target`].
pub struct AppRunResult {
    /// Final formal verdict (`Safe`, `Unsafe`, or `Unknown`).
    pub verdict: Verdict,
    /// Name of the engine that decided the target, if any.
    pub winner_engine: Option<String>,
    /// Raw witness text for counterexample replay when `verdict` is `Unsafe`.
    pub witness: Option<String>,
    /// Proof or counterexample certificate returned by the winning engine.
    pub certificate: Option<Certificate>,
    /// Wall-clock runtime in milliseconds.
    pub wall_ms: u64,
    /// True when the verdict was satisfied from the content-addressed proof cache.
    pub cached: bool,
    /// Full portfolio outcome when engines actually executed (not cached).
    pub outcome: Option<PortfolioOutcome>,
}

/// Runs a Formal App BTOR2 target through the staged engine portfolio with
/// optional proof caching and certificate export.
pub fn run_app_target(
    s: &Session,
    model_path: &Path,
    btor_text: &str,
    opts: AppRunOpts<'_>,
) -> AppRunResult {
    let cache_ctx = if s.prove_cache
        && s.certificates.is_none()
        && s.prove_bound.is_none()
        && !s.stop.load(Ordering::SeqCst)
    {
        opts.cache_tag.map(|tag| {
            let dir = s
                .prove_cache_dir
                .clone()
                .unwrap_or_else(|| s.workdir.join("prove_cache"));
            let key = cache::cache_key_tagged(tag, btor_text);
            (dir, key, tag)
        })
    } else {
        None
    };

    if let Some((ref dir, ref key, _)) = cache_ctx {
        if s.prove_cache_mode.can_read() {
            if let Some(eng) = cache::lookup_app(dir, key) {
                return AppRunResult {
                    verdict: Verdict::Safe,
                    winner_engine: Some(eng),
                    witness: None,
                    certificate: None,
                    wall_ms: 0,
                    cached: true,
                    outcome: None,
                };
            }
        }
    }

    let req = CheckRequest {
        model: model_path.to_path_buf(),
        format: ModelFormat::Btor2,
        timeout: opts.timeout,
        effort: opts.effort,
        max_depth: opts.max_depth,
    };
    let plan = informal_engine::selector::plan_for_model(
        opts.engines,
        &req.model,
        req.format,
        opts.explicit_filter,
        req.effort,
        req.timeout,
    );
    let cfg = plan
        .config
        .with_require_cert(opts.require_cert || s.certificates.is_some());
    let o = portfolio::run_scheduled(
        &plan.schedule,
        &req,
        None,
        Some(s.stop.as_ref()),
        opts.lemma_hub,
        cfg,
    );

    let verdict = portfolio::verdict(&o);
    let winner_engine = o.winner.as_ref().map(|w| w.engine.clone());
    let witness = o.winner.as_ref().and_then(|w| w.witness.clone());
    let certificate = o.winner.as_ref().and_then(|w| w.certificate.clone());
    let wall_ms = o.wall_ms as u64;

    if verdict.is_definitive() {
        if let (Some(dir), Some(w)) = (&s.certificates, &o.winner) {
            let label = opts.cert_label.unwrap_or_else(|| {
                model_path
                    .file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or("app")
            });
            match informal_bmc::certificate::write(
                dir,
                model_path,
                &w.engine,
                &verdict,
                w.certificate.as_ref(),
            ) {
                Ok(sum) => s.log(&format!("{label}: {}", sum.line())),
                Err(e) => s.log(&format!("{label}: certificate not written: {e:#}")),
            }
        }
    }
    if verdict == Verdict::Safe {
        if let Some((dir, key, tag)) = cache_ctx {
            let winner_is_prover = winner_engine.as_deref().is_some_and(|wname| {
                opts.engines.iter().any(|e| {
                    e.name() == wname && {
                        let caps = e.capabilities();
                        caps.proves && caps.kind != EngineKind::Bmc
                    }
                })
            });
            if s.prove_cache_mode.can_write() && s.prove_bound.is_none() && winner_is_prover {
                if let Some(eng) = winner_engine.as_deref() {
                    cache::store_app(&dir, &key, tag, eng, wall_ms);
                }
            }
        }
    }

    AppRunResult {
        verdict,
        winner_engine,
        witness,
        certificate,
        wall_ms,
        cached: false,
        outcome: Some(o),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Kind;
    use std::sync::atomic::AtomicUsize;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    const SAFE_BTOR: &str = "\
1 sort bitvec 3
2 sort bitvec 1
3 zero 1
4 state 1 cnt
5 init 1 4 3
6 one 1
7 add 1 4 6
8 constd 1 5
9 eq 2 4 8
10 ite 1 9 3 7
11 next 1 4 10
12 constd 1 6
13 eq 2 4 12
14 bad 13
";

    const UNSAFE_BTOR: &str = "\
1 sort bitvec 3
2 sort bitvec 1
3 zero 1
4 state 1 cnt
5 init 1 4 3
6 one 1
7 add 1 4 6
8 next 1 4 7
9 constd 1 2
10 eq 2 4 9
11 bad 10
";

    #[test]
    fn cache_key_tagged_namespaces_distinct_tags_and_fpv() {
        let k_sec = cache::cache_key_tagged("sec", SAFE_BTOR);
        let k_xprop = cache::cache_key_tagged("xprop", SAFE_BTOR);
        let k_spv = cache::cache_key_tagged("spv", SAFE_BTOR);
        let k_assert_tag = cache::cache_key_tagged("assert", SAFE_BTOR);
        let k_fpv_assert = cache::cache_key(Kind::Assert, SAFE_BTOR);
        let k_fpv_cover = cache::cache_key(Kind::Cover, SAFE_BTOR);

        assert_eq!(k_sec.len(), 64);
        assert_eq!(k_sec, cache::cache_key_tagged("sec", SAFE_BTOR));
        assert_ne!(k_sec, k_xprop);
        assert_ne!(k_xprop, k_spv);
        assert_ne!(k_sec, k_fpv_assert);
        assert_ne!(k_assert_tag, k_fpv_assert);
        assert_ne!(k_assert_tag, k_fpv_cover);
    }

    #[test]
    fn run_app_target_scheduled_safe_unsafe_and_cache_hit() {
        let engines = informal_bmc::engines();
        if engines.is_empty() {
            return;
        }
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("informal-app-runner-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let safe_path = dir.join("safe.btor2");
        let unsafe_path = dir.join("unsafe.btor2");
        std::fs::write(&safe_path, SAFE_BTOR).unwrap();
        std::fs::write(&unsafe_path, UNSAFE_BTOR).unwrap();

        let mut s = Session::new(engines.clone(), dir.join("work"));
        s.prove_cache = true;
        s.prove_cache_dir = Some(dir.join("cache"));

        let hub = LemmaHub::is_enabled().then(|| Arc::new(LemmaHub::new()));
        let opts = |tag: &'static str| AppRunOpts {
            engines: &engines,
            explicit_filter: false,
            timeout: Duration::from_secs(15),
            effort: Effort::Standard,
            max_depth: None,
            lemma_hub: hub.clone(),
            cache_tag: Some(tag),
            cert_label: Some("unit_safe"),
            require_cert: false,
        };

        // 1. First run proves the safe model and populates the app cache.
        let r1 = run_app_target(&s, &safe_path, SAFE_BTOR, opts("sec"));
        assert_eq!(r1.verdict, Verdict::Safe);
        assert!(!r1.cached);
        assert!(r1.winner_engine.is_some());
        assert!(r1.outcome.is_some());

        // 2. Second run with the same tag hits the proof cache instantaneously.
        let r2 = run_app_target(&s, &safe_path, SAFE_BTOR, opts("sec"));
        assert_eq!(r2.verdict, Verdict::Safe);
        assert!(r2.cached);
        assert_eq!(r2.wall_ms, 0);
        assert_eq!(r2.winner_engine, r1.winner_engine);
        assert!(r2.outcome.is_none());

        // 3. Different app tag misses cache (strict namespace isolation).
        let r3 = run_app_target(&s, &safe_path, SAFE_BTOR, opts("xprop"));
        assert_eq!(r3.verdict, Verdict::Safe);
        assert!(!r3.cached);

        // 4. Unsafe model is refuted and never cached.
        let r4 = run_app_target(&s, &unsafe_path, UNSAFE_BTOR, opts("sec"));
        assert!(matches!(r4.verdict, Verdict::Unsafe { depth: Some(2) }));
        assert!(!r4.cached);
        let r5 = run_app_target(&s, &unsafe_path, UNSAFE_BTOR, opts("sec"));
        assert!(matches!(r5.verdict, Verdict::Unsafe { depth: Some(2) }));
        assert!(!r5.cached);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
