use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "informal-hwmcc-it-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn verify_certifaiger(model: &Path, witness: &Path) {
    let root = repo_root();
    let certifaiger = root.join("tools/certifaiger/bin/certifaiger");
    let aigsplit = root.join("tools/aiger/aigsplit");
    let aigtocnf = root.join("tools/aiger/aigtocnf");
    let kissat = root.join("tools/kissat/build/kissat");
    if !(certifaiger.is_file() && aigsplit.is_file() && aigtocnf.is_file() && kissat.is_file()) {
        return;
    }
    let dir = temp_dir("certifaiger");
    let check_aig = dir.join("check.aig");

    let c = Command::new(&certifaiger)
        .current_dir(&dir)
        .arg(model)
        .arg(witness)
        .arg(&check_aig)
        .output()
        .unwrap();
    assert!(
        c.status.success(),
        "certifaiger failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&c.stdout),
        String::from_utf8_lossy(&c.stderr)
    );

    let sp = Command::new(&aigsplit)
        .current_dir(&dir)
        .arg("-n")
        .arg("check.aig")
        .arg("split_")
        .output()
        .unwrap();
    assert!(
        sp.status.success(),
        "aigsplit failed: {}",
        String::from_utf8_lossy(&sp.stderr)
    );

    let mut parts: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".aig") && n != "check.aig")
        })
        .collect();
    parts.sort();
    assert!(!parts.is_empty(), "certifaiger produced no check outputs");

    for part in parts {
        let cnf = part.with_extension("aig.cnf");
        let a = Command::new(&aigtocnf)
            .arg(&part)
            .arg(&cnf)
            .output()
            .unwrap();
        assert!(
            a.status.success(),
            "aigtocnf failed on {}: {}",
            part.display(),
            String::from_utf8_lossy(&a.stderr)
        );
        let k = Command::new(&kissat)
            .arg("-q")
            .arg("--unsat")
            .arg(&cnf)
            .output()
            .unwrap();
        assert_eq!(
            k.status.code(),
            Some(20),
            "kissat did not return UNSAT (20) on {} (got {:?})",
            part.display(),
            k.status.code()
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

fn verify_aigsim(model: &Path, witness: &Path) {
    let aigsim = repo_root().join("tools/aiger/aigsim");
    if !aigsim.is_file() {
        return;
    }
    let head = std::fs::read(model)
        .unwrap()
        .split(|&b| b == b'\n')
        .next()
        .unwrap_or(&[])
        .to_vec();
    let head_str = String::from_utf8_lossy(&head);
    let cols: Vec<&str> = head_str.split_whitespace().collect();
    let old_style = cols.len() < 7 || cols[6] == "0";

    let mut cmd = Command::new(&aigsim);
    if old_style {
        cmd.arg("-m");
    }
    let out = cmd
        .arg("-w")
        .arg("-2")
        .arg(model)
        .arg(witness)
        .output()
        .unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && combined.contains("Trace is a witness for: { b"),
        "aigsim did not confirm witness:\n{combined}"
    );
}

fn verify_btorsim(model: &Path, witness: &Path) {
    let btorsim = repo_root().join("tools/btor2tools/build/bin/btorsim");
    if !btorsim.is_file() {
        return;
    }
    let out = Command::new(&btorsim)
        .arg("-c")
        .arg(model)
        .arg(witness)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "btorsim -c rejected witness:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn bit_level_safe_models_emit_certifaiger_witnesses_from_tmp_cwd() {
    let bin = env!("CARGO_BIN_EXE_informal-hwmcc");
    let models = repo_root().join("tests/models");
    let dir = temp_dir("aig-safe");

    // Covers invariant, clock-folded two-step parity latch, k-induction, and multi-term safety.
    for name in [
        "stuck_latch_safe.aag",
        "clocked_safe.aag",
        "delay_safe.aag",
        "split_safe.aag",
    ] {
        let model = models.join(name);
        let sat_out = dir.join(format!("{name}.sat"));
        let unsat_out = dir.join(format!("{name}.unsat.aig"));
        let out = Command::new(bin)
            .current_dir(std::env::temp_dir())
            .arg(&model)
            .arg(&sat_out)
            .arg(&unsat_out)
            .arg("--timeout")
            .arg("30")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{name}: non-zero exit ({:?}), stderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "unsat\n",
            "{name}: stdout must be exact single-line 'unsat', stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(unsat_out.is_file(), "{name}: missing unsat witness");
        assert!(!sat_out.exists(), "{name}: sat witness must not be written");
        verify_certifaiger(&model, &unsat_out);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bit_level_unsafe_models_emit_aigsim_witnesses() {
    let bin = env!("CARGO_BIN_EXE_informal-hwmcc");
    let models = repo_root().join("tests/models");
    let dir = temp_dir("aig-unsafe");

    for name in [
        "counter2_unsafe.aag",
        "toggle_unsafe.aag",
        "split_unsafe.aag",
    ] {
        let model = models.join(name);
        let sat_out = dir.join(format!("{name}.sat"));
        let unsat_out = dir.join(format!("{name}.unsat.aig"));
        let out = Command::new(bin)
            .current_dir(std::env::temp_dir())
            .arg(&model)
            .arg(&sat_out)
            .arg(&unsat_out)
            .arg("--timeout")
            .arg("30")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "sat\n");
        assert!(sat_out.is_file(), "{name}: missing sat witness");
        assert!(
            !unsat_out.exists(),
            "{name}: unsat witness must not be written"
        );
        verify_aigsim(&model, &sat_out);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn word_level_btor2_unsafe_emits_btorsim_witness_and_safe_prints_unsat() {
    let bin = env!("CARGO_BIN_EXE_informal-hwmcc");
    let models = repo_root().join("tests/models");
    let dir = temp_dir("btor2");

    let unsafe_model = models.join("counter.btor2");
    let sat_out = dir.join("counter.sat");
    let out = Command::new(bin)
        .current_dir(std::env::temp_dir())
        .arg(&unsafe_model)
        .arg(&sat_out)
        .arg("--timeout")
        .arg("30")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "sat\n");
    assert!(sat_out.is_file());
    verify_btorsim(&unsafe_model, &sat_out);

    let safe_model = dir.join("safe.btor2");
    std::fs::write(
        &safe_model,
        "\
1 sort bitvec 1
2 zero 1
3 state 1 x
4 init 1 3 2
5 next 1 3 3
6 bad 3
",
    )
    .unwrap();
    let safe_sat = dir.join("safe.sat");
    let out = Command::new(bin)
        .current_dir(std::env::temp_dir())
        .arg(&safe_model)
        .arg(&safe_sat)
        .arg("--timeout")
        .arg("30")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "unsat\n");
    assert!(!safe_sat.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stutter_k1_simple_path_kind_certifies_via_hwmcc_binary() {
    let bin = env!("CARGO_BIN_EXE_informal-hwmcc");
    let dir = temp_dir("stutter-k1");
    // 1-latch Mealy safety model proved at k = 1 with simple-path self-loop blocking:
    // input 2 (i), latch 4 (l, init 0, next = l & !i), bad = l & i.
    let model = dir.join("stutter_k1.aag");
    std::fs::write(
        &model,
        "\
aag 4 1 1 0 2 1
2
4 6
8
6 4 3
8 4 2
",
    )
    .unwrap();
    let sat_out = dir.join("stutter.sat");
    let unsat_out = dir.join("stutter.unsat.aig");
    let out = Command::new(bin)
        .current_dir(std::env::temp_dir())
        .arg(&model)
        .arg(&sat_out)
        .arg(&unsat_out)
        .arg("--only")
        .arg("informal-kind")
        .arg("--timeout")
        .arg("30")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "unsat\n");
    assert!(unsat_out.is_file());
    verify_certifaiger(&model, &unsat_out);

    // Also verify `.aag` extension produces ASCII AIGER per HWMCC CLI spec.
    let unsat_aag = dir.join("stutter.unsat.aag");
    let out_aag = Command::new(bin)
        .current_dir(std::env::temp_dir())
        .arg(&model)
        .arg(&sat_out)
        .arg(&unsat_aag)
        .arg("--only")
        .arg("informal-kind")
        .arg("--timeout")
        .arg("30")
        .output()
        .unwrap();
    assert!(out_aag.status.success());
    assert_eq!(String::from_utf8_lossy(&out_aag.stdout), "unsat\n");
    let text = std::fs::read_to_string(&unsat_aag).unwrap();
    assert!(
        text.starts_with("aag "),
        "expected ASCII AIGER header for .aag output"
    );
    verify_certifaiger(&model, &unsat_aag);
    let _ = std::fs::remove_dir_all(&dir);
}
