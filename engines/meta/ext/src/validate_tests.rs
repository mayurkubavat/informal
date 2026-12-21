//! Unit tests for structured `{cert}` / `{cex}` artifact validation and witness replay.

use super::*;
use crate::parse_config;
use informal_aig::{Aig, Init};
use informal_engine::{CheckRequest, RunContext};
use std::time::Duration;

fn models() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/models")
}

#[test]
fn recovers_unsafe_purely_from_validated_cex_file_without_stdout_pattern() {
    // Fake engine prints NOTHING matching any regex, only writes a valid
    // AIGER witness to `{cex}`.
    let toml = r#"
[[engine]]
name = "file-only-cex"
program = "sh"
args = ["-c", "printf '1\\nb0\\n00\\n1\\n1\\n1\\n0\\n.\\n' > \"$2\"", "sh", "{model}", "{cex}"]
formats = ["aiger"]
finds_bugs = true
validate_files = true
"#;
    let e = parse_config(toml).unwrap().remove(0);
    let req = CheckRequest::new(
        models().join("counter2_unsafe.aag"),
        ModelFormat::Aiger,
        Duration::from_secs(5),
    );
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(r.verdict, Verdict::Unsafe { depth: Some(3) });
    assert!(r.witness.as_deref().unwrap().contains("informalw 1"));
}

#[test]
fn withdraws_unsafe_when_cex_file_fails_replay() {
    // Fake engine claims SAT on stdout, but writes a bogus witness where en=0
    // so the 2-bit counter never reaches 3.
    let toml = r#"
[[engine]]
name = "bogus-cex"
program = "sh"
args = ["-c", "echo SAT; printf '1\\nb0\\n00\\n0\\n0\\n0\\n0\\n.\\n' > \"$2\"", "sh", "{model}", "{cex}"]
formats = ["aiger"]
finds_bugs = true
validate_files = true
[engine.patterns]
unsafe = '(?m)^SAT$'
"#;
    let e = parse_config(toml).unwrap().remove(0);
    let req = CheckRequest::new(
        models().join("counter2_unsafe.aag"),
        ModelFormat::Aiger,
        Duration::from_secs(5),
    );
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert!(
        matches!(r.verdict, Verdict::Unknown { ref reason } if reason.contains("failed validation")),
        "expected withdrawal, got {:?}",
        r.verdict
    );
    assert!(r.witness.is_none());
}

#[test]
fn withdraws_safe_when_cert_file_is_corrupt() {
    let toml = r#"
[[engine]]
name = "corrupt-cert"
program = "sh"
args = ["-c", "echo UNSAT; echo 'not valid aiger' > \"$2\"", "sh", "{model}", "{cert}"]
formats = ["aiger"]
proves = true
validate_files = true
[engine.patterns]
safe = '(?m)^UNSAT$'
"#;
    let e = parse_config(toml).unwrap().remove(0);
    let req = CheckRequest::new(
        models().join("split_safe.aag"),
        ModelFormat::Aiger,
        Duration::from_secs(5),
    );
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert!(
        matches!(r.verdict, Verdict::Unknown { ref reason } if reason.contains("certificate rejected")),
        "expected withdrawal, got {:?}",
        r.verdict
    );
}

#[test]
fn never_promotes_unknown_to_safe_from_trivial_btor2_sort_line() {
    // Engine prints no verdict (so stdout/exit classification is Unknown) and writes
    // a trivial `1 sort bitvec 1` line to `{cert}` — must NEVER be promoted to Safe!
    let toml = r#"
[[engine]]
name = "fake-btor-cert"
program = "sh"
args = ["-c", "echo '1 sort bitvec 1' > \"$2\"", "sh", "{model}", "{cert}"]
formats = ["btor2"]
proves = true
validate_files = true
"#;
    let e = parse_config(toml).unwrap().remove(0);
    let req = CheckRequest::new(
        models().join("counter.btor2"),
        ModelFormat::Btor2,
        Duration::from_secs(5),
    );
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert!(
        matches!(r.verdict, Verdict::Unknown { .. }),
        "trivial Btor2 sort line must NEVER promote Unknown to Safe, got {:?}",
        r.verdict
    );
}

#[test]
fn replay_rejects_malformed_bits_and_init_expr_violations() {
    // 1. Malformed bit value `2` must be rejected, not silently coerced to false.
    let mut g = Aig::new();
    let x = g.input();
    g.bads.push(x);
    let bad_tok = "informalw 1\ndepth 0\ninit\n@0 i0=2\n";
    assert!(
        replay_named_on_aig(&g, bad_tok, 0).is_err(),
        "malformed bit value `2` must fail witness replay"
    );

    // 2. Init::Expr latch `y = x` (where `x` is Init::Free): witness claiming x=1, y=0
    //    violates `Init::Expr` and must be rejected!
    let mut g2 = Aig::new();
    let a = g2.latch(Init::Free);
    let b = g2.latch(Init::Expr(a));
    g2.set_next(a, a);
    g2.set_next(b, b);
    let neq = g2.xor(a, b);
    g2.bads.push(neq);

    let forged_expr_init = "informalw 1\ndepth 0\ninit l0=1 l1=0\n@0\n";
    let err = replay_named_on_aig(&g2, forged_expr_init, 0).unwrap_err();
    assert!(
        err.contains("Init::Expr"),
        "expected Init::Expr violation error, got: {err}"
    );
}

#[test]
fn ric3_cert_file_validation_works_end_to_end() {
    if find_executable("ric3").is_none() {
        informal_engine::tool_missing("ric3 binary not on PATH");
        return;
    }
    let cfg = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config/engines.toml");
    let engines = crate::load(&cfg).unwrap();
    let ric3 = engines
        .iter()
        .find(|e| e.name() == "ric3-ic3")
        .expect("ric3-ic3 in config/engines.toml");

    let safe_req = CheckRequest::new(
        models().join("split_safe.aag"),
        ModelFormat::Aiger,
        Duration::from_secs(10),
    );
    let safe_res = ric3
        .check(&safe_req, &RunContext::new(Duration::from_secs(10)))
        .unwrap();
    assert_eq!(safe_res.verdict, Verdict::Safe);

    let unsafe_req = CheckRequest::new(
        models().join("counter2_unsafe.aag"),
        ModelFormat::Aiger,
        Duration::from_secs(10),
    );
    let unsafe_res = ric3
        .check(&unsafe_req, &RunContext::new(Duration::from_secs(10)))
        .unwrap();
    assert_eq!(unsafe_res.verdict, Verdict::Unsafe { depth: Some(3) });
    assert!(unsafe_res
        .witness
        .as_deref()
        .is_some_and(|w| w.starts_with("informalw 1\ndepth 3")));
}
