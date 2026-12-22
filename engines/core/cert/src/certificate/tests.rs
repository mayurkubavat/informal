use super::circuit::{copy, good, mux, two_step_circuit};
use super::*;
use informal_aig::{aiger, neg, var, Init, Lit, FALSE};
use informal_sat::Sat;

fn sat() -> Box<dyn Sat> {
    informal_sat::best()
}

/// What Certifaiger asks of a witness circuit for `g`, with this
/// crate's own checks: the new bad output is unreachable by plain
/// 1-induction (base and inductive step), and wherever it is false the
/// model's bad outputs are false too. `w` may be the circuit as built
/// or as read back from its file: the shared inputs and latches are
/// its first ones. (Certifaiger's reset and transition conditions
/// compare the shared latches, which are copies here.)
fn accepted(g: &Aig, wit: &Witness, w: &Aig) -> Result<(), String> {
    assert_eq!(w.bads.len(), 1);
    assert_eq!(w.constraints.len(), g.constraints.len());
    certify::check_kind_paths(w, &[], false, 1, &sat, &|| false)?;
    // Safety: a state where P' holds but the model is bad. The model's
    // bad outputs are built again here, over the shared leaves.
    let mut leaf = vec![FALSE; g.nodes.len()];
    for (k, &i) in wit.inputs.iter().enumerate() {
        leaf[var(i) as usize] = w.inputs[k];
    }
    for (k, &l) in wit.latches.iter().enumerate() {
        let init = g.latches.iter().find(|x| x.lit == l).unwrap().init;
        assert!(matches!(init, Init::Expr(_)) || w.latches[k].init == init);
        leaf[var(l) as usize] = w.latches[k].lit;
    }
    let mut m = w.clone();
    let cone = certify::cone(g, &[]);
    let model = copy(&mut m, g, &cone, &leaf);
    let model_bad = neg(good(&mut m, g, &model));
    m.bads = vec![m.and(neg(w.bads[0]), model_bad)];
    m.latches.iter_mut().for_each(|l| l.init = Init::Free);
    match certify::check_unsafe(&m, 0, &sat, &|| false) {
        Err(e) if e.starts_with("unsafe fails: no counterexample") => Ok(()),
        Err(e) => Err(e),
        Ok(()) => Err("the witness property does not imply the model's".into()),
    }
}

fn check(g: &Aig, cert: &Certificate) -> Result<(), String> {
    let w = witness_circuit(g, cert).unwrap();
    accepted(g, &w, &w.circuit)
}

fn check_cert(g: &Aig, cert: &Certificate) -> Result<(), String> {
    check(g, cert)
}

/// Two latches that toggle together from 0; bad = they differ.
fn twins() -> Aig {
    let mut g = Aig::new();
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    g.set_next(a, neg(a));
    g.set_next(b, neg(b));
    let bad = g.xor(a, b);
    g.bads.push(bad);
    g
}

#[test]
fn invariant_circuits_are_inductive_only_for_real_invariants() {
    let g = twins();
    let (a, b) = (g.latches[0].lit, g.latches[1].lit);
    let cert = |clauses| Certificate::Invariant { clauses };
    assert_eq!(
        check(&g, &cert(vec![vec![neg(a), b], vec![a, neg(b)]])),
        Ok(())
    );
    // Holds at first, not after a step.
    assert_eq!(
        check(&g, &cert(vec![vec![neg(a)], vec![neg(b)]])),
        Err("step fails".into())
    );
    // Does not hold at first.
    assert_eq!(check(&g, &cert(vec![vec![a]])), Err("base fails".into()));
    // A literal that is no latch is refused.
    assert!(witness_circuit(&g, &cert(vec![vec![g.bads[0]]])).is_err());
}

/// a' = in & !a, then b, c and d each take the one before: all from
/// 0. a is never true twice in a row, so neither are two neighbours:
/// bad = d & c is unreachable. That is 3-inductive and not 2-inductive
/// (d & c in the next state is b & a two states before it).
fn delay() -> Aig {
    let mut g = Aig::new();
    let i = g.input();
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    let c = g.latch(Init::Zero);
    let d = g.latch(Init::Zero);
    let n = g.and(i, neg(a));
    g.set_next(a, n);
    g.set_next(b, a);
    g.set_next(c, b);
    g.set_next(d, c);
    let bad = g.and(d, c);
    g.bads.push(bad);
    g
}

#[test]
fn k_induction_circuits_carry_base_and_step() {
    let g = delay();
    let kind = |k| Certificate::KInduction {
        k,
        clauses: vec![],
        simple_path: false,
    };
    // The proof depth itself, checked by certify.
    let never = || false;
    assert!(certify::check_kind_paths(&g, &[], false, 2, &sat, &never).is_err());
    assert_eq!(
        certify::check_kind_paths(&g, &[], false, 3, &sat, &never),
        Ok(0)
    );
    assert_eq!(check(&g, &kind(3)), Ok(()));
    // A larger depth is a proof too.
    assert_eq!(check(&g, &kind(5)), Ok(()));
    // Too shallow: the circuit is not inductive.
    assert_eq!(check(&g, &kind(2)), Err("step fails".into()));
    // With a strengthening invariant, depth 1 is enough.
    let (a, b, c) = (g.latches[0].lit, g.latches[1].lit, g.latches[2].lit);
    let inv = vec![vec![neg(a), neg(b)], vec![neg(b), neg(c)]];
    assert!(certify::check_kind_paths(&g, &[], false, 1, &sat, &never).is_err());
    assert_eq!(
        check(
            &g,
            &Certificate::KInduction {
                k: 1,
                clauses: inv,
                simple_path: false,
            }
        ),
        Ok(())
    );
    // An unsafe variant (bad = d & a, reached at step 4): no depth
    // gives an inductive circuit, because the base is inside it.
    let mut u = delay();
    let (a, d) = (u.latches[0].lit, u.latches[3].lit);
    u.bads = vec![u.and(d, a)];
    assert!(certify::check_unsafe(&u, 4, &sat, &never).is_ok());
    for k in 1..=4 {
        assert!(check(&u, &kind(k)).is_err(), "depth {k}");
    }
    // A proof that needed the simple-path condition has no circuit.
    let sp = Certificate::KInduction {
        k: 3,
        clauses: vec![],
        simple_path: true,
    };
    assert!(witness_circuit(&g, &sp)
        .unwrap_err()
        .contains("simple-path"));
}

/// clk toggles from 0; a takes the clock (or an input that the
/// constraint keeps low), b takes a. b is the clock two steps ago, so
/// bad = b & !clk is unreachable; it is not inductive in one step.
fn clocked() -> Aig {
    let mut g = Aig::new();
    let i = g.input();
    let clk = g.latch(Init::Zero);
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    g.set_next(clk, neg(clk));
    let n = g.or(clk, i);
    g.set_next(a, n);
    g.set_next(b, a);
    g.constraints.push(neg(i));
    let bad = g.and(b, neg(clk));
    g.bads.push(bad);
    g
}

#[test]
fn two_step_circuits_follow_the_folded_check() {
    let g = clocked();
    let (clk, b) = (g.latches[0].lit, g.latches[2].lit);
    // On even steps the clock is low and b is too.
    let inv = vec![vec![neg(clk)], vec![neg(b)]];
    assert_eq!(certify::check_folded(&g, &inv, &sat), Ok(()));
    assert_eq!(
        check(
            &g,
            &Certificate::TwoStep {
                clauses: inv.clone(),
            }
        ),
        Ok(())
    );
    // The same clauses are not a one-step invariant.
    assert_eq!(
        check(&g, &Certificate::Invariant { clauses: inv }),
        Err("step fails".into())
    );
    // Without them nothing ties the remembered state down.
    assert!(certify::check_folded(&g, &[], &sat).is_err());
    assert_eq!(
        check(&g, &Certificate::TwoStep { clauses: vec![] }),
        Err("step fails".into())
    );
}

/// Whenever the tool's own check accepts a folded k-induction proof,
/// its witness circuit is accepted too, at every depth, on a model
/// where the proof needs depth and on one with constraints. (The
/// circuit can be accepted where the check is not: it is a proof of
/// its own, and on a safe model that is no error.) On an unsafe model
/// neither is.
#[test]
fn folded_k_induction_circuits_agree_with_the_folded_check() {
    let never = || false;
    let fold = |k: usize, g: &Aig, inv: &[Vec<Lit>]| {
        let check = certify::check_kind_folded(g, inv, k, &sat, &never);
        let cert = Certificate::TwoStepKInduction {
            k: k as u32,
            clauses: inv.to_vec(),
            simple_path: false,
        };
        (check, check_cert(g, &cert))
    };
    // The delay line with a free-running clock beside it.
    let with_clock = |mut g: Aig| {
        let c = g.latch(Init::Zero);
        g.set_next(c, neg(c));
        g
    };
    let g = with_clock(delay());
    let phase = vec![vec![neg(g.latches[4].lit)]];
    let mut proved = 0;
    for k in 1..=3 {
        let (check, circuit) = fold(k, &g, &phase);
        // Otherwise the proof needed loop-free paths, or the depth is
        // too shallow for the check.
        if check == Ok(0) {
            assert_eq!(circuit, Ok(()), "depth {k}");
            proved += 1;
        }
    }
    assert!(proved > 0);
    // A reachable bad state (d & a, at step 4): no depth passes.
    let mut u = delay();
    let (a, d) = (u.latches[0].lit, u.latches[3].lit);
    u.bads = vec![u.and(d, a)];
    let u = with_clock(u);
    let phase_u = vec![vec![neg(u.latches[4].lit)]];
    for k in 1..=3 {
        let (check, circuit) = fold(k, &u, &phase_u);
        assert!(check.is_err() && circuit.is_err(), "depth {k}");
    }
    // clocked(), with its constraint: proved at depth 1 with the phase
    // and b low on even steps, and not with the wrong phase.
    let g = clocked();
    let (clk, b) = (g.latches[0].lit, g.latches[2].lit);
    let (check, circuit) = fold(1, &g, &[vec![neg(clk)], vec![neg(b)]]);
    assert_eq!((check, circuit), (Ok(0), Ok(())));
    let (check, circuit) = fold(1, &g, &[vec![clk]]);
    assert!(check.is_err() && circuit.is_err());
    // A proof at k >= 2 that needed loop-free paths still has no circuit.
    let sp = Certificate::TwoStepKInduction {
        k: 2,
        clauses: vec![],
        simple_path: true,
    };
    assert!(witness_circuit(&g, &sp)
        .unwrap_err()
        .contains("simple-path"));
}

/// A model with a Mealy bad output (depends on input `i`) and a self-looping
/// unreachable latch state `x = 1`:
/// - `x` starts at 0; `x' = x` (so `x` stays 0 on every reachable trace,
///   and `x = 1` self-loops forever).
/// - `bad = x & i`.
///
/// Plain 1-induction fails (`x = 1, i = 0` is good and steps to `x = 1, i = 1`
/// which is bad), while `k = 1` simple-path k-induction succeeds (`x_0 != x_1`
/// eliminates the self-loop!). The stutter-collapsed witness circuit must
/// pass every Certifaiger obligation on this safe model and fail if `bad`
/// becomes reachable.
#[test]
fn stutter_k1_simple_path_witness_certifies_mealy_self_loop_and_rejects_unsafe() {
    let mut g = Aig::new();
    let i = g.input();
    let x = g.latch(Init::Zero);
    let toggle = g.latch(Init::Zero);
    g.set_next(x, x);
    // `toggle` can either stutter (`i = 0`) or flip (`i = 1`), exercising both
    // stutter and non-stutter transitions on reachable traces.
    let t_next = g.xor(toggle, i);
    g.set_next(toggle, t_next);
    let bad = g.and(x, i);
    g.bads.push(bad);

    let never = || false;
    // Plain 1-induction fails; simple-path 1-induction succeeds with differ > 0.
    assert!(certify::check_kind_paths(&g, &[], false, 1, &sat, &never).is_err());
    let differ = certify::check_kind_paths(&g, &[], true, 1, &sat, &never).unwrap();
    assert!(differ > 0, "expected simple-path constraint to be required");

    // Stutter-collapsed witness circuit passes all Certifaiger checks!
    let sp_k1 = Certificate::KInduction {
        k: 1,
        clauses: vec![],
        simple_path: true,
    };
    assert_eq!(check(&g, &sp_k1), Ok(()));
    // Round-trip through binary AIGER witness file.
    let wit = witness_circuit(&g, &sp_k1).unwrap();
    let bytes = witness_file(&g, &wit, "mealy_stutter.aig");
    let parsed = aiger::read(&bytes).unwrap();
    assert_eq!(accepted(&g, &wit, &parsed), Ok(()));

    // If `x` can become 1 (unsafe!), the witness circuit MUST fail.
    let mut u = g.clone();
    u.set_next(x, i);
    assert!(check(&u, &sp_k1).is_err());

    // Folded (two-step) k = 1 simple-path variant with a toggling clock:
    let mut gf = Aig::new();
    let fi = gf.input();
    let clk = gf.latch(Init::Zero);
    let fx = gf.latch(Init::Zero);
    let ft = gf.latch(Init::Zero);
    gf.set_next(clk, neg(clk));
    gf.set_next(fx, fx);
    // `ft` updates only on odd steps (clk == 1) and can either stutter or flip.
    let step_en = gf.and(clk, fi);
    let ft_next = gf.xor(ft, step_en);
    gf.set_next(ft, ft_next);
    let fbad = gf.and(fx, fi);
    gf.bads.push(fbad);
    let phase = vec![vec![neg(clk)]];
    let fdiffer = certify::check_kind_folded(&gf, &phase, 1, &sat, &never).unwrap();
    assert!(fdiffer > 0, "expected folded simple-path to be required");
    let sp_f1 = Certificate::TwoStepKInduction {
        k: 1,
        clauses: phase.clone(),
        simple_path: true,
    };
    assert_eq!(check(&gf, &sp_f1), Ok(()));
    let mut uf = gf.clone();
    uf.set_next(fx, fi);
    assert!(check(&uf, &sp_f1).is_err());
}

#[test]
fn circuit_invariant_witness_verifies_inductive_and_rejects_invalid_aux() {
    // Latches (a, b, c) start at (0, 0, 0); `a' = inp, b' = inp, c' = (a != b)`,
    // `bad = c`. `!bad` alone is NOT 1-step inductive (`a != b` steps to `c' = 1`),
    // so both `!(a & !b)` and `!(!a & b)` are needed. Express them via `aux_ands`
    // (`x = a & !b`, `y = !a & b`, clauses `[!x], [!y]`) with zero extra latches.
    let mut g = Aig::new();
    let inp = g.input();
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    let c = g.latch(Init::Zero);
    let neq = g.xor(a, b);
    g.set_next(a, inp);
    g.set_next(b, inp);
    g.set_next(c, neq);
    g.bads.push(c);

    let n = g.nodes.len() as u32;
    let aux_x = 2 * n;
    let aux_y = 2 * (n + 1);
    let valid = Certificate::CircuitInvariant {
        aux_ands: vec![(a, neg(b)), (neg(a), b)],
        clauses: vec![vec![neg(c)], vec![neg(aux_x)], vec![neg(aux_y)]],
        two_step: false,
    };
    assert_eq!(check(&g, &valid), Ok(()));
    assert_eq!(
        certify::check_circuit(
            &g,
            &[(a, neg(b)), (neg(a), b)],
            &[vec![neg(c)], vec![neg(aux_x)], vec![neg(aux_y)]],
            &informal_sat::best
        ),
        Ok(())
    );
    let w = witness_circuit(&g, &valid).unwrap();
    assert_eq!(w.circuit.latches.len(), g.latches.len());

    // Weakening to only `[!c, !x]` fails consecution (`a=0, b=1, c=0 -> c'=1`).
    let weak = Certificate::CircuitInvariant {
        aux_ands: vec![(a, neg(b))],
        clauses: vec![vec![neg(c)], vec![neg(aux_x)]],
        two_step: false,
    };
    assert!(check(&g, &weak).is_err());

    // Referencing a primary input inside `aux_ands` must be rejected.
    let with_inp = Certificate::CircuitInvariant {
        aux_ands: vec![(a, inp)],
        clauses: vec![vec![neg(aux_x)]],
        two_step: false,
    };
    assert!(witness_circuit(&g, &with_inp).is_err());
}

#[test]
fn folded_circuit_invariant_witness_verifies_two_step_and_rejects_weak() {
    // Period-2 toggle-clock AIG:
    // - `clk` starts at 0 and toggles every cycle (`clk' = !clk`).
    // - On even steps (`clk = 0`): `a' = inp, b' = !inp`, `c' = (a != b)`.
    // - On odd steps (`clk = 1`):  `a' = inp, b' = inp`,  `c' = 0`.
    // - `bad = c`.
    // On even steps `clk = 0, c = 0, a == b`, while on odd steps `clk = 1` and
    // `a != b`. Express `a == b` via pure-state `aux_ands` (`x = a & !b`,
    // `y = !a & b`, clauses `[!clk], [!c], [!x], [!y]`) with `two_step: true`.
    let mut g = Aig::new();
    let inp = g.input();
    let clk = g.latch(Init::Zero);
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    let c = g.latch(Init::Zero);
    g.set_next(clk, neg(clk));
    g.set_next(a, inp);
    let b_next = mux(&mut g, clk, inp, neg(inp));
    g.set_next(b, b_next);
    let neq = g.xor(a, b);
    let c_next = g.and(neg(clk), neq);
    g.set_next(c, c_next);
    g.bads.push(c);

    let n = g.nodes.len() as u32;
    let aux_x = 2 * n;
    let aux_y = 2 * (n + 1);
    let aux_ands = vec![(a, neg(b)), (neg(a), b)];
    let clauses = vec![
        vec![neg(clk)],
        vec![neg(c)],
        vec![neg(aux_x)],
        vec![neg(aux_y)],
    ];
    assert_eq!(
        certify::check_folded_circuit(&g, &aux_ands, &clauses, &sat),
        Ok(())
    );
    let valid = Certificate::CircuitInvariant {
        aux_ands: aux_ands.clone(),
        clauses: clauses.clone(),
        two_step: true,
    };
    assert_eq!(check(&g, &valid), Ok(()));

    // Round-trip through binary AIGER witness file and re-verify.
    let w = witness_circuit(&g, &valid).unwrap();
    assert!(w.circuit.latches.len() > g.latches.len());
    let bytes = witness_file(&g, &w, "folded_circuit.aig");
    let parsed = aiger::read(&bytes).unwrap();
    assert_eq!(accepted(&g, &w, &parsed), Ok(()));

    // The same clauses are NOT a 1-step invariant (odd steps have clk = 1 and a != b).
    let one_step = Certificate::CircuitInvariant {
        aux_ands,
        clauses,
        two_step: false,
    };
    assert_eq!(check(&g, &one_step), Err("step fails".into()));

    // Weakening by dropping `[!aux_y]` allows `clk=0, a=0, b=1, c=0 -> c'=1`.
    let weak_aux = vec![(a, neg(b))];
    let weak_clauses = vec![vec![neg(clk)], vec![neg(c)], vec![neg(aux_x)]];
    assert!(certify::check_folded_circuit(&g, &weak_aux, &weak_clauses, &sat).is_err());
    let weak = Certificate::CircuitInvariant {
        aux_ands: weak_aux,
        clauses: weak_clauses,
        two_step: true,
    };
    assert!(check(&g, &weak).is_err());

    // Referencing a primary input inside `aux_ands` must be rejected by both
    // `check_folded_circuit` and `witness_circuit`.
    let inp_aux = vec![(a, inp)];
    let inp_clauses = vec![vec![neg(clk)], vec![neg(aux_x)]];
    assert!(certify::check_folded_circuit(&g, &inp_aux, &inp_clauses, &sat).is_err());
    let with_inp = Certificate::CircuitInvariant {
        aux_ands: inp_aux,
        clauses: inp_clauses,
        two_step: true,
    };
    assert!(witness_circuit(&g, &with_inp).is_err());
}

#[test]
fn traces_become_aiger_witnesses_only_when_they_replay() {
    // counter2: 2-bit counter with enable, bad = (q == 3).
    let mut g = Aig::new();
    let en = g.input();
    let q0 = g.latch(Init::Zero);
    let q1 = g.latch(Init::Free);
    let n0 = g.xor(q0, en);
    let carry = g.and(q0, en);
    let n1 = g.xor(q1, carry);
    g.set_next(q0, n0);
    g.set_next(q1, n1);
    let bad = g.and(q0, q1);
    g.bads.push(bad);
    let steps = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    // q0 has Init::Zero and q1 starts free: valid init "01" reaches 3 in one enabled step.
    assert_eq!(
        aiger_witness(&g, "01", &steps(&["1", "0"])).unwrap(),
        "1\nb0\n01\n1\n0\n.\n"
    );
    // Spoofed init "11" violates q0's Init::Zero and must be rejected.
    assert!(
        aiger_witness(&g, "11", &steps(&["1", "0"])).is_err(),
        "spoofed init on Init::Zero latch must be rejected"
    );
    assert!(aiger_witness(&g, "00", &steps(&["1", "0"]))
        .unwrap_err()
        .contains("does not reach a bad state"));
    assert!(aiger_witness(&g, "0", &steps(&["1"])).is_err());
    assert!(aiger_witness(&g, "01", &[]).is_err());
}

#[test]
fn a_proof_without_a_witness_circuit_leaves_a_summary_that_says_why() {
    let dir = std::env::temp_dir().join(format!("informal-cert-unit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/models/delay_safe.aag");
    let cert = Certificate::KInduction {
        k: 3,
        clauses: vec![],
        simple_path: true,
    };
    let s = write(&dir, &model, "informal-kind", &Verdict::Safe, Some(&cert)).unwrap();
    assert_eq!((s.file.clone(), s.checker.clone()), (None, None));
    assert_eq!(s.evidence, "k-induction");
    assert!(s.note.as_deref().unwrap().contains("simple-path"));
    assert!(s
        .line()
        .starts_with("certificate: none (the k-induction proof"));
    assert_eq!(summaries(&dir).unwrap()[0].1, s);
    // A trace for a SAFE verdict is refused the same way.
    let trace = Certificate::Trace {
        init: "0000".into(),
        inputs: vec!["0".into()],
    };
    let s = write(&dir, &model, "x", &Verdict::Safe, Some(&trace)).unwrap();
    assert!(s.note.unwrap().contains("does not fit the verdict"));
    // The same proof without the condition is written.
    let cert = Certificate::KInduction {
        k: 3,
        clauses: vec![],
        simple_path: false,
    };
    let s = write(&dir, &model, "informal-kind", &Verdict::Safe, Some(&cert)).unwrap();
    assert_eq!(s.file.as_deref(), Some("delay_safe.aag.cert.aig"));
    assert_eq!(s.k, Some(3));
    assert!(dir.join("delay_safe.aag.cert.aig").is_file());
    assert_eq!(s.note, None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A bit-blasted Btor2 model is not numbered inputs first: the symbol
/// table must name the literals of the model file that is written.
#[test]
fn the_mapping_uses_the_written_models_numbering() {
    let mut g = Aig::new();
    let a = g.latch(Init::One);
    let i = g.input();
    let b = g.latch(Init::Zero);
    let n = g.and(a, neg(i));
    g.set_next(a, n);
    g.set_next(b, neg(a));
    // a can only fall, and b is "a was low": never both.
    let bad = g.and(b, a);
    g.bads.push(bad);
    let inv = vec![vec![neg(a), neg(b)]];
    assert_eq!(certify::check(&g, &inv, &sat), Ok(()));
    let w = witness_circuit(&g, &Certificate::Invariant { clauses: inv }).unwrap();
    let file = aiger::read(&aiger::write_binary(&g)).unwrap();
    let bytes = witness_file(&g, &w, "m.aig");
    let text = String::from_utf8_lossy(&bytes);
    // In the file: input 2, then latches 4 (a, starts at 1) and 6 (b).
    assert!(text.contains("i0 = 2\nl0 = 4\nl1 = 6\nc\n"), "{text}");
    assert_eq!(file.inputs, [2]);
    assert_eq!(
        file.latches
            .iter()
            .map(|l| (l.lit, l.init))
            .collect::<Vec<_>>(),
        [(4, Init::One), (6, Init::Zero)]
    );
    let r = aiger::read(&bytes).unwrap();
    assert_eq!(
        (r.latches[0].init, r.latches[1].init),
        (Init::One, Init::Zero)
    );
}

#[test]
fn witness_files_map_the_model_and_read_back() {
    let g = clocked();
    let w = two_step_circuit(
        &g,
        &[vec![neg(g.latches[0].lit)], vec![neg(g.latches[2].lit)]],
    )
    .unwrap();
    let bytes = witness_file(&g, &w, "clocked.aig");
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("i0 = 2\nl0 = 4\nl1 = 6\nl2 = 8\nc\nWITNESS b0 clocked.aig\n"));
    let r = aiger::read(&bytes).unwrap();
    assert_eq!(r.inputs.len(), 1);
    assert_eq!(r.latches.len(), w.circuit.latches.len());
    assert_eq!((r.bads.len(), r.constraints.len()), (1, 1));
    assert_eq!(accepted(&g, &w, &r), Ok(()));
}

fn verify_with_btorsim(btor_text: &str, witness_text: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let sim = root.join("tools/btor2tools/build/bin/btorsim");
    if !sim.is_file() {
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "informal-btor2-wit-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mpath = dir.join("model.btor2");
    let wpath = dir.join("witness.btor2");
    std::fs::write(&mpath, btor_text).unwrap();
    std::fs::write(&wpath, witness_text).unwrap();
    let out = std::process::Command::new(&sim)
        .arg("-c")
        .arg(&mpath)
        .arg(&wpath)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "btorsim -c rejected witness:\n{}\nstdout: {}\nstderr: {}",
        witness_text,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn btor2_witness_handles_free_init_multibit_and_no_next_state() {
    // 4-bit counter with an uninitialized free start state, an expression-initialized
    // state, a 4-bit input, and a state without `next` (free every cycle).
    // Bad holds when x == 0b1010 and free_reg == 0b0101 after step 2.
    let btor_text = "\
1 sort bitvec 1
2 sort bitvec 4
3 zero 1
4 one 1
5 input 2 din
6 state 2 x
7 state 2 free_reg
8 const 2 1010
9 const 2 0101
10 add 2 6 5
11 next 2 6 10
12 eq 1 6 8
13 eq 1 7 9
14 and 1 12 13
15 state 1 seen
16 init 1 15 3
17 next 1 15 4
18 and 1 15 14
19 bad 18
";
    let model = informal_ir::parse(btor_text).unwrap();
    let g = informal_aig::btor::from_btor2(&model).unwrap();
    let t = certify::find_unsafe(&g, 1, &sat, &|| false).unwrap();
    let init: String = t.init.iter().map(|&b| if b { '1' } else { '0' }).collect();
    let inputs: Vec<String> = t
        .inputs
        .iter()
        .map(|f| f.iter().map(|&b| if b { '1' } else { '0' }).collect())
        .collect();
    let wit = btor2_witness(&model, &g, &init, &inputs).unwrap();
    assert!(wit.starts_with("sat\nb0\n#0\n"), "{wit}");
    assert!(
        wit.contains("#1\n"),
        "expected #1 for state without next:\n{wit}"
    );
    assert!(wit.contains("@0\n") && wit.contains("@1\n"), "{wit}");
    assert!(wit.ends_with(".\n"), "{wit}");
    verify_with_btorsim(btor_text, &wit);

    // A corrupted trace must be refused.
    let bad_init = "0".repeat(g.latches.len());
    let bad_in = vec!["0".repeat(g.inputs.len()); 2];
    assert!(btor2_witness(&model, &g, &bad_init, &bad_in).is_err());
}

#[test]
fn btor2_witness_confirms_repo_counter_model() {
    let model_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/models/counter.btor2");
    let btor_text = std::fs::read_to_string(&model_path).unwrap();
    let model = informal_ir::parse(&btor_text).unwrap();
    let g = informal_aig::btor::from_btor2(&model).unwrap();
    let t = certify::find_unsafe(&g, 7, &sat, &|| false).unwrap();
    let init: String = t.init.iter().map(|&b| if b { '1' } else { '0' }).collect();
    let inputs: Vec<String> = t
        .inputs
        .iter()
        .map(|f| f.iter().map(|&b| if b { '1' } else { '0' }).collect())
        .collect();
    let wit = btor2_witness(&model, &g, &init, &inputs).unwrap();
    assert!(wit.starts_with("sat\nb0\n#0\n"), "{wit}");
    verify_with_btorsim(&btor_text, &wit);
}

#[test]
fn two_step_kind_circuit_rejects_depth_overflow() {
    let mut g = Aig::new();
    let l = g.latch(Init::Zero);
    g.set_next(l, l);
    g.bads.push(l);
    assert!(
        circuit::two_step_kind_circuit(&g, &[], usize::MAX / 2).is_err(),
        "two_step_kind_circuit must reject 2 * k + 2 overflow cleanly"
    );
}
