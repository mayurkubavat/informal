//! Shared integration-test utilities for `informal-fpv`.

#![allow(dead_code)]

use informal_engine::{CheckRequest, Engine, ModelFormat, RunContext, Verdict};
use informal_fpv::lp::load_upf;
use informal_fpv::session::{Clock, Kind, Property};
use informal_fpv::{Flavor, Session, Shell, Status};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

static SEQ: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir(pub PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn new_temp(prefix: &str, tag: &str) -> TempDir {
    TempDir(temp_dir(prefix, tag))
}

pub fn temp_dir(prefix: &str, tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn core_engines() -> Option<Vec<Arc<dyn Engine>>> {
    let mut e = informal_bmc::engines();
    if e.is_empty() {
        informal_engine::tool_missing("needs in-house SAT engines (CaDiCaL)");
        return None;
    }
    e.extend(informal_liveness::engines());
    e.extend(informal_bitwuzla::engines());
    Some(e)
}

pub fn core_engines_sat_liveness() -> Option<Vec<Arc<dyn Engine>>> {
    let mut eng = informal_bmc::engines();
    if eng.is_empty() {
        informal_engine::tool_missing("needs CaDiCaL");
        return None;
    }
    eng.extend(informal_liveness::engines());
    Some(eng)
}

pub fn make_shell(dir: &TempDir, sub: &str, certs: Option<PathBuf>) -> Option<Shell> {
    let eng = core_engines_sat_liveness()?;
    let mut sess = Session::new(eng, dir.0.join(sub));
    sess.certificates = certs;
    Some(Shell::new(sess, Flavor::Jg))
}

pub fn find_tool(rel: &str) -> Option<PathBuf> {
    let dir = std::env::var("INFORMAL_TOOLS_DIR").ok()?;
    let p = PathBuf::from(dir).join(rel);
    p.is_file().then_some(p)
}

/// Verifies every emitted `certifaiger` witness circuit in `cert_dir`.
pub fn verify_certifaiger_dir(cert_dir: &Path) -> usize {
    let summaries = informal_bmc::certificate::summaries(cert_dir)
        .expect("certificate summaries must be readable");
    let mut verified_safe = 0usize;
    for (_, sum) in summaries {
        if sum.verdict != "safe" || sum.checker.is_none() {
            continue;
        }
        assert_eq!(
            sum.checker.as_deref(),
            Some("certifaiger"),
            "expected certifaiger checker for safe verdict: {sum:?}"
        );
        let cert_file = cert_dir.join(
            sum.file
                .as_deref()
                .expect("safe certificate must name witness .cert.aig"),
        );
        let model_file = cert_dir.join(
            sum.bit_level_model
                .as_deref()
                .expect("Btor2 safe certificate must emit .model.aig"),
        );
        assert!(cert_file.is_file(), "missing {}", cert_file.display());
        assert!(model_file.is_file(), "missing {}", model_file.display());
        let parsed_cert = informal_aig::load(&cert_file).expect("valid AIGER witness circuit");
        assert!(!parsed_cert.bads.is_empty());

        if let Some(cf) = find_tool("certifaiger/bin/certifaiger") {
            let check_aig = cert_dir.join(format!(
                "cf_check_{}_{}.aig",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let out = Command::new(&cf)
                .arg(&model_file)
                .arg(&cert_file)
                .arg(&check_aig)
                .output()
                .expect("failed to execute certifaiger");
            assert!(
                out.status.success(),
                "certifaiger rejected {}: {}",
                cert_file.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            let bmc0 = informal_bmc::Bmc {
                max_depth: Some(0),
                step: 1,
            };
            let req = CheckRequest::new(
                check_aig.clone(),
                ModelFormat::Aiger,
                Duration::from_secs(15),
            );
            let res = bmc0
                .check(&req, &RunContext::new(Duration::from_secs(15)))
                .expect("combinational check of certifaiger obligation");
            let _ = std::fs::remove_file(&check_aig);
            assert!(
                matches!(res.verdict, Verdict::Safe)
                    || matches!(&res.verdict, Verdict::Unknown { reason } if reason.starts_with("bound")),
                "certifaiger combinational obligation must be UNSAT, got {:?}",
                res.verdict
            );
        }
        verified_safe += 1;
    }
    verified_safe
}

pub fn verify_aigsim_traces_dir(cert_dir: &Path) -> usize {
    let summaries = informal_bmc::certificate::summaries(cert_dir)
        .expect("certificate summaries must be readable");
    let mut verified_cex = 0usize;
    for (_, sum) in summaries {
        if sum.verdict != "unsafe" || sum.checker.as_deref() != Some("aigsim") {
            continue;
        }
        let trace_file = cert_dir.join(sum.file.as_deref().expect("trace file"));
        let model_file = cert_dir.join(sum.bit_level_model.as_deref().expect("model.aig"));
        assert!(trace_file.is_file(), "missing {}", trace_file.display());
        assert!(model_file.is_file(), "missing {}", model_file.display());
        if let Some(aigsim) = find_tool("aiger/aigsim") {
            let out = Command::new(&aigsim)
                .arg("-c")
                .arg(&model_file)
                .arg(&trace_file)
                .output()
                .expect("failed to execute aigsim");
            assert!(
                out.status.success(),
                "aigsim rejected trace {}: {}",
                trace_file.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        verified_cex += 1;
    }
    verified_cex
}

pub fn prop_status(sh: &Shell, name: &str) -> Status {
    sh.session
        .borrow()
        .props
        .iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| {
            let names: Vec<_> = sh
                .session
                .borrow()
                .props
                .iter()
                .map(|p| format!("{}={:?}", p.name, p.status))
                .collect();
            panic!("property `{name}` not found; available: {names:?}")
        })
        .status
        .clone()
}

pub fn make_lp_session(dir: &TempDir, sv_name: &str, sv: &str, top: &str) -> Option<Session> {
    let eng = informal_bmc::engines();
    if eng.is_empty() {
        informal_engine::tool_missing("needs CaDiCaL");
        return None;
    }
    let sv_path = dir.0.join(sv_name);
    std::fs::write(&sv_path, sv).unwrap();
    let mut s = Session::new(eng, dir.0.join("work"));
    s.design.files.push(sv_path);
    s.elaborate(Some(top.to_string())).expect("elaborate");
    s.clocks.push(Clock {
        signal: "clk".into(),
        edge: "posedge",
        factor: 1,
        phase: 0,
    });
    s.reset = Some("!rst_n".into());
    Some(s)
}

pub fn load_upf_str(dir: &TempDir, s: &mut Session, name: &str, upf: &str) {
    let upf_path = dir.0.join(name);
    std::fs::write(&upf_path, upf).unwrap();
    load_upf(s, &upf_path, None, None, false).expect("load_upf");
}

pub fn find_assert<'a>(s: &'a Session, needle: &str) -> &'a Property {
    s.props
        .iter()
        .find(|p| p.kind == Kind::Assert && p.name.contains(needle))
        .unwrap_or_else(|| {
            panic!(
                "missing assert matching `{needle}`; available: {:#?}",
                s.props
                    .iter()
                    .map(|p| (&p.name, &p.status))
                    .collect::<Vec<_>>()
            )
        })
}
