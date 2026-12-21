use super::*;
use informal_engine::EngineKind;
use std::path::Path;
use std::sync::Arc;

fn sh_engine(name: &str, script: &str, extra: &str) -> Arc<dyn Engine> {
    let toml = format!(
        "[[engine]]\nname = \"{name}\"\nprogram = \"sh\"\nargs = [\"-c\", '''{script}''', \"sh\", \"{{model}}\"]\nformats = [\"btor2\"]\n{extra}"
    );
    parse_config(&toml).unwrap().remove(0)
}

fn req(timeout_ms: u64) -> CheckRequest {
    CheckRequest::new(
        "x.btor2".into(),
        ModelFormat::Btor2,
        Duration::from_millis(timeout_ms),
    )
}

#[test]
fn reads_verdict_from_output_patterns() {
    let pats = "[engine.patterns]\nsafe = '(?m)^unsat$'\nunsafe = '(?m)^sat$'\n";
    let e = sh_engine("p", "echo sat; echo b0", pats);
    let r = e
        .check(&req(5_000), &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(r.verdict, Verdict::Unsafe { depth: None });
    let e = sh_engine("p", "echo unsat", pats);
    assert_eq!(
        e.check(&req(5_000), &RunContext::new(Duration::from_secs(5)))
            .unwrap()
            .verdict,
        Verdict::Safe
    );
}

#[test]
fn streams_output_lines_while_running() {
    let pats = "[engine.patterns]\nsafe = '(?m)^unsat$'\n";
    // The second line only comes after the first was forwarded.
    let e = sh_engine("s", "echo one; echo warn >&2; sleep 0.3; echo unsat", pats);
    let (tx, rx) = std::sync::mpsc::channel();
    let mut ctx = RunContext::new(Duration::from_secs(5));
    ctx.progress = Some(tx);
    let t = std::thread::spawn(move || {
        let first = rx.recv_timeout(Duration::from_millis(250)).ok();
        let rest: Vec<_> = rx.iter().collect();
        (first, rest)
    });
    let r = e.check(&req(5_000), &ctx).unwrap();
    drop(ctx);
    assert_eq!(r.verdict, Verdict::Safe);
    let (first, rest) = t.join().unwrap();
    let first = first.expect("a line before the engine exits");
    assert_eq!(first.engine, "s");
    let mut lines: Vec<_> = std::iter::once(first)
        .chain(rest)
        .filter_map(|p| p.output)
        .collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            ("one".to_string(), false),
            ("unsat".to_string(), false),
            ("warn".to_string(), true)
        ]
    );
}

#[test]
fn exit_codes_and_depth() {
    let extra = "witness_on_stdout = true\n[engine.exit_codes]\nsafe = [20]\nunsafe = [10]\n[engine.patterns]\ndepth = 'frame (\\d+)'\n";
    let e = sh_engine("x", "echo asserted in frame 7; exit 10", extra);
    let r = e
        .check(&req(5_000), &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(r.verdict, Verdict::Unsafe { depth: Some(7) });
    assert!(r.witness.unwrap().contains("frame 7"));
    let e = sh_engine("x", "exit 20", extra);
    assert_eq!(
        e.check(&req(5_000), &RunContext::new(Duration::from_secs(5)))
            .unwrap()
            .verdict,
        Verdict::Safe
    );
}

#[test]
fn model_path_is_passed_through() {
    let e = sh_engine(
        "echo",
        "case \"$1\" in *x.btor2) echo unsat;; esac",
        "[engine.patterns]\nsafe = 'unsat'\n",
    );
    assert_eq!(
        e.check(&req(5_000), &RunContext::new(Duration::from_secs(5)))
            .unwrap()
            .verdict,
        Verdict::Safe
    );
}

#[test]
fn kills_the_process_at_the_deadline() {
    let e = sh_engine("sleeper", "exec sleep 30", "");
    let t = Instant::now();
    let r = e
        .check(&req(200), &RunContext::new(Duration::from_millis(200)))
        .unwrap();
    assert_eq!(
        r.verdict,
        Verdict::Unknown {
            reason: "timeout".into()
        }
    );
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn kills_grandchildren_too() {
    // `sh` forks `sleep`; killing only `sh` would leave the pipe open.
    let e = sh_engine("forker", "sleep 30; echo done", "");
    let t = Instant::now();
    let r = e
        .check(&req(200), &RunContext::new(Duration::from_millis(200)))
        .unwrap();
    assert_eq!(
        r.verdict,
        Verdict::Unknown {
            reason: "timeout".into()
        }
    );
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "took {:?}",
        t.elapsed()
    );
}

#[test]
fn reports_a_missing_binary() {
    let toml = "[[engine]]\nname = \"ghost\"\nprogram = \"/nonexistent/informal-engine\"\nformats = [\"aiger\"]\n";
    let e = parse_config(toml).unwrap().remove(0);
    assert!(e
        .check(&req(100), &RunContext::new(Duration::from_millis(100)))
        .is_err());
}

#[test]
fn shipped_config_parses() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config/engines.toml");
    let engines = load(&path).unwrap();
    assert!(engines.len() >= 4);
    let by = |name: &str| {
        engines
            .iter()
            .find(|e| e.name() == name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .capabilities()
    };
    let pono = by("pono-ic3ia");
    assert_eq!(pono.domain, EngineDomain::WordLevel);
    assert_eq!(pono.kind, EngineKind::Ic3);
    assert!(pono.arrays);
    let pono_sa = by("pono-ic3sa");
    assert_eq!(pono_sa.domain, EngineDomain::WordLevel);
    assert_eq!(pono_sa.kind, EngineKind::Ic3);
    assert!(pono_sa.arrays);
    let avr = by("avr");
    assert_eq!(avr.domain, EngineDomain::WordLevel);
    assert_eq!(avr.kind, EngineKind::Ic3);
    assert!(avr.arrays);
    let ric3 = by("ric3-ic3");
    assert_eq!(ric3.domain, EngineDomain::BitLevel);
    assert_eq!(ric3.kind, EngineKind::Ic3);
    assert!(!ric3.arrays);
    let bmc = by("btormc");
    assert_eq!(bmc.domain, EngineDomain::WordLevel);
    assert_eq!(bmc.kind, EngineKind::Bmc);
    assert!(bmc.arrays);
}

fn models() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/models")
}

/// A fake engine that prints a hand-written AIGER witness for the 2-bit
/// counter (en high for three cycles, q reaches 3): the result carries
/// it as a named witness, by the model's symbol table.
#[test]
fn converts_an_aiger_counterexample_to_a_named_witness() {
    let toml = r#"
[[engine]]
name = "fake-aig"
program = "sh"
args = ["-c", "echo 'Output 0 was asserted in frame 3.'; printf '1\\nb0\\n00\\n1\\n1\\n1\\n0\\n.\\n'", "sh", "{model}"]
formats = ["aiger"]
finds_bugs = true
cex_witness = true
[engine.patterns]
unsafe = 'was asserted in frame \d+'
depth = 'was asserted in frame (\d+)'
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
    assert_eq!(
        r.witness.as_deref(),
        Some(
            "informalw 1\ndepth 3\ninit counter.q[0]=0 counter.q[1]=0\n\
             @0 counter.en=1\n@1 counter.en=1\n@2 counter.en=1\n@3 counter.en=0\n"
        )
    );
}

/// The same for a Btor2 witness (rIC3 `--cex` on a .btor2 model).
#[test]
fn converts_a_btor2_counterexample_to_a_named_witness() {
    let frames: String = (1..=7).map(|k| format!("#{k}\\n@{k}\\n")).collect();
    let toml = format!(
        r#"
[[engine]]
name = "fake-btor"
program = "sh"
args = ["-c", "printf 'SAT\\nsat\\nb0\\n#0\\n0 000 cnt\\n@0\\n{frames}.\\n'", "sh", "{{model}}"]
formats = ["btor2"]
finds_bugs = true
cex_witness = true
[engine.patterns]
unsafe = '(?m)^SAT$'
"#
    );
    let e = parse_config(&toml).unwrap().remove(0);
    let req = CheckRequest::new(
        models().join("counter.btor2"),
        ModelFormat::Btor2,
        Duration::from_secs(5),
    );
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    let w = r.witness.unwrap();
    assert!(
        w.starts_with("informalw 1\ndepth 7\ninit cnt[0]=0 cnt[1]=0 cnt[2]=0\n@0\n@1\n"),
        "{w}"
    );
    // A witness that does not fit the model is dropped (a note goes to
    // the engine log) rather than passed on.
    let bad = toml.replace("0 000 cnt", "0 00 cnt");
    let e = parse_config(&bad).unwrap().remove(0);
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert!(matches!(r.verdict, Verdict::Unsafe { .. }) && r.witness.is_none());
}

#[test]
fn bitblasts_btor2_to_binary_aiger_for_aiger_only_engine() {
    let toml = r#"
[[engine]]
name = "fake-aiger-only"
program = "sh"
args = ["-c", "head -c 4 \"$1\" | grep -qx 'aig ' && echo SAFE || echo BADHDR", "sh", "{model}"]
formats = ["aiger"]
proves = true
[engine.patterns]
safe = '(?m)^SAFE$'
"#;
    let e = parse_config(toml).unwrap().remove(0);
    assert!(
        e.capabilities().formats.contains(&ModelFormat::Btor2),
        "bit-level AIGER external engines should advertise Btor2 via bit-blasting"
    );
    let req = CheckRequest::new(
        models().join("counter.btor2"),
        ModelFormat::Btor2,
        Duration::from_secs(5),
    );
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(r.verdict, Verdict::Safe);

    // An unparseable Btor2 fails cleanly in bit-blasting without running the engine.
    let bad_path =
        std::env::temp_dir().join(format!("informal-bad-btor2-{}.btor2", std::process::id()));
    std::fs::write(&bad_path, "not valid btor2\n").unwrap();
    let bad_req = CheckRequest::new(bad_path.clone(), ModelFormat::Btor2, Duration::from_secs(5));
    let r = e
        .check(&bad_req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    let _ = std::fs::remove_file(&bad_path);
    assert!(
        matches!(r.verdict, Verdict::Unknown { ref reason } if reason.contains("bit-blast to AIGER failed")),
        "unexpected verdict: {:?}",
        r.verdict
    );
}

#[test]
fn abc_checks_btor2_models_including_expr_init() {
    let prog = if validate::find_executable("abc").is_some() {
        "abc"
    } else if validate::find_executable("yosys-abc").is_some() {
        "yosys-abc"
    } else {
        informal_engine::tool_missing("needs abc or yosys-abc on PATH");
        return;
    };
    let cfg_text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config/engines.toml"),
    )
    .unwrap()
    .replace("program = \"abc\"", &format!("program = \"{prog}\""));
    let engines = parse_config(&cfg_text).unwrap();
    let pdr = engines.iter().find(|e| e.name() == "abc-pdr").unwrap();
    let pdr_pp = engines.iter().find(|e| e.name() == "abc-pdr-pp").unwrap();

    // Unsafe Btor2 counter reaches bad at depth 7.
    let unsafe_req = CheckRequest::new(
        models().join("counter.btor2"),
        ModelFormat::Btor2,
        Duration::from_secs(10),
    );
    for eng in [pdr, pdr_pp] {
        let r = eng
            .check(&unsafe_req, &RunContext::new(Duration::from_secs(10)))
            .unwrap();
        assert_eq!(
            r.verdict,
            Verdict::Unsafe { depth: Some(7) },
            "{} failed on counter.btor2",
            eng.name()
        );
    }

    // Safe tied-init Btor2 miter with non-constant Init::Expr: two latches
    // initialized to the same free input x and holding their value must stay equal.
    let expr_init_btor2 = "\
1 sort bitvec 1
2 input 1 x
3 state 1 a
4 state 1 b
5 init 1 3 2
6 init 1 4 2
7 next 1 3 3
8 next 1 4 4
9 neq 1 3 4
10 bad 9
";
    let safe_path = std::env::temp_dir().join(format!(
        "informal-abc-expr-init-{}.btor2",
        std::process::id()
    ));
    std::fs::write(&safe_path, expr_init_btor2).unwrap();
    let safe_req = CheckRequest::new(
        safe_path.clone(),
        ModelFormat::Btor2,
        Duration::from_secs(10),
    );
    for eng in [pdr, pdr_pp] {
        let r = eng
            .check(&safe_req, &RunContext::new(Duration::from_secs(10)))
            .unwrap();
        assert_eq!(
            r.verdict,
            Verdict::Safe,
            "{} failed on tied Init::Expr Btor2",
            eng.name()
        );
    }
    let _ = std::fs::remove_file(&safe_path);
}

#[test]
fn stages_ascii_aiger_to_binary_when_binary_aiger_requested() {
    let toml = r#"
[[engine]]
name = "fake-binary-aiger"
program = "sh"
args = ["-c", "head -c 4 \"$1\" | grep -qx 'aig ' && echo SAFE || echo BADHDR", "sh", "{model}"]
formats = ["aiger"]
binary_aiger = true
proves = true
[engine.patterns]
safe = '(?m)^SAFE$'
"#;
    let e = parse_config(toml).unwrap().remove(0);
    let req = CheckRequest::new(
        models().join("clocked_safe.aag"),
        ModelFormat::Aiger,
        Duration::from_secs(5),
    );
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(r.verdict, Verdict::Safe);
}

#[test]
fn stop_reason_distinguishes_cancel_from_timeout() {
    let ctx_timeout = RunContext::new(Duration::from_millis(0));
    assert_eq!(stop_reason(&ctx_timeout), "timeout");

    let ctx_cancel = RunContext::new(Duration::from_secs(60));
    ctx_cancel.cancel.cancel();
    assert_eq!(stop_reason(&ctx_cancel), "cancelled");
}

#[test]
fn preprocess_failure_does_not_fall_back_to_raw_model() {
    // A safety-only engine with `preprocess = true` advertises `liveness = true` because
    // preprocessing reduces liveness to safety. If `stage_aiger` fails on a model, it MUST
    // return `Unknown` instead of passing the un-reduced model to the external tool!
    let toml = r#"
[[engine]]
name = "pp-fail-closed"
program = "sh"
args = ["-c", "echo SAFE", "sh", "{model}"]
formats = ["aiger"]
proves = true
preprocess = true
[engine.patterns]
safe = '(?m)^SAFE$'
"#;
    let e = parse_config(toml).unwrap().remove(0);
    assert!(e.capabilities().liveness);
    let bad_path = std::env::temp_dir().join(format!(
        "informal-pp-fail-closed-{}.aag",
        std::process::id()
    ));
    std::fs::write(&bad_path, "not valid aiger\n").unwrap();
    let req = CheckRequest::new(bad_path.clone(), ModelFormat::Aiger, Duration::from_secs(5));
    let r = e
        .check(&req, &RunContext::new(Duration::from_secs(5)))
        .unwrap();
    let _ = std::fs::remove_file(&bad_path);
    assert!(
        matches!(r.verdict, Verdict::Unknown { .. }),
        "preprocess failure must fail closed rather than running on raw model, got {:?}",
        r.verdict
    );
}
