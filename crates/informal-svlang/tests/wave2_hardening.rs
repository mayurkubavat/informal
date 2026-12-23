//! Wave 2 hardening tests for `informal-svlang`:
//! - Unified `svlang` multi-clock SVA lowering (`s_eventually`, `Or`, `Delay`,
//!   `AnyEdge`/`iff`, `FirstMatch`, `proc_en`, dual safety+liveness, precondition covers).
//! - Structured `Lowered::x_sources` & `Lowered::anyconst_states` and forced
//!   `options.zero_init = false` (immune to `SVLANG_BTOR2_ZERO_INIT=1`).
//! - `INF-H6`: guarded `initial` block cycle-0 checks on multi-clock designs with
//!   unconditional `model_step` `_sva_init_t0` and fail-closed loops.
//! - `INF-M2`: procedural `checker` enabling-condition propagation through `case` / `default`.

use informal_ir::{Model, Op, Sort};
use informal_svlang::Request;
use std::collections::HashMap;
use std::path::PathBuf;

fn write_sv(tag: &str, name: &str, src: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("informal-svlang-w2-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("{name}.sv"));
    std::fs::write(&f, src).unwrap();
    f
}

fn btor_lines<'a>(btor: &'a str, op: &str) -> Vec<&'a str> {
    btor.lines()
        .filter(|l| l.split_whitespace().nth(1) == Some(op))
        .collect()
}

/// Minimal bit-vector evaluator for small `informal_ir::Model` circuits (width <= 64)
/// used to semantically verify Btor2 `bad` / `constraint` / `next` behavior.
struct BtorEval<'a> {
    model: &'a Model,
    states: HashMap<u32, u64>,
}

impl<'a> BtorEval<'a> {
    fn new(model: &'a Model) -> Self {
        let mut this = Self {
            model,
            states: HashMap::new(),
        };
        // Initialize all states with explicit `init` lines; uninitialized states default to 0.
        let mut init_vals = HashMap::new();
        for line in model.lines() {
            if line.op == Op::State {
                this.states.insert(line.id, 0);
            }
        }
        let empty = HashMap::new();
        for line in model.lines() {
            if line.op == Op::Init {
                let st_id = line.args[0] as u32;
                let v = this.eval_node(line.args[1], &empty);
                init_vals.insert(st_id, v);
            }
        }
        for (st, v) in init_vals {
            this.states.insert(st, v);
        }
        this
    }

    fn width_of(&self, id: u32) -> u32 {
        match self
            .model
            .line(id)
            .and_then(|l| l.sort)
            .and_then(|s| self.model.sort(s))
        {
            Some(Sort::BitVec(w)) => w,
            _ => 1,
        }
    }

    fn mask(w: u32) -> u64 {
        if w >= 64 {
            u64::MAX
        } else {
            (1u64 << w) - 1
        }
    }

    fn eval_node(&self, arg: i64, inputs: &HashMap<String, u64>) -> u64 {
        let neg = arg < 0;
        let id = arg.unsigned_abs() as u32;
        let line = self.model.line(id).expect("valid node id");
        let w = self.width_of(id);
        let m = Self::mask(w);
        let val = match line.op {
            Op::Zero => 0,
            Op::One => 1,
            Op::Ones => m,
            Op::Const => u64::from_str_radix(&line.nums[0], 2).unwrap_or(0) & m,
            Op::Constd => line.nums[0].parse::<u64>().unwrap_or(0) & m,
            Op::Consth => u64::from_str_radix(&line.nums[0], 16).unwrap_or(0) & m,
            Op::Input => {
                let sym = line.symbol.as_deref().unwrap_or("");
                inputs
                    .get(sym)
                    .or_else(|| sym.rsplit('.').next().and_then(|leaf| inputs.get(leaf)))
                    .copied()
                    .unwrap_or(0)
                    & m
            }
            Op::State => self.states.get(&id).copied().unwrap_or(0) & m,
            Op::Not => (!self.eval_node(line.args[0], inputs)) & m,
            Op::And => {
                (self.eval_node(line.args[0], inputs) & self.eval_node(line.args[1], inputs)) & m
            }
            Op::Or => {
                (self.eval_node(line.args[0], inputs) | self.eval_node(line.args[1], inputs)) & m
            }
            Op::Xor => {
                (self.eval_node(line.args[0], inputs) ^ self.eval_node(line.args[1], inputs)) & m
            }
            Op::Eq => u64::from(
                self.eval_node(line.args[0], inputs) == self.eval_node(line.args[1], inputs),
            ),
            Op::Neq => u64::from(
                self.eval_node(line.args[0], inputs) != self.eval_node(line.args[1], inputs),
            ),
            Op::Implies => {
                let a = self.eval_node(line.args[0], inputs) & 1;
                let b = self.eval_node(line.args[1], inputs) & 1;
                u64::from(a == 0 || b != 0)
            }
            Op::Iff => {
                let a = self.eval_node(line.args[0], inputs) & 1;
                let b = self.eval_node(line.args[1], inputs) & 1;
                u64::from(a == b)
            }
            Op::Redor => u64::from(self.eval_node(line.args[0], inputs) != 0),
            Op::Redand => {
                let aw = self.width_of(line.args[0].unsigned_abs() as u32);
                u64::from(self.eval_node(line.args[0], inputs) == Self::mask(aw))
            }
            Op::Ite => {
                if (self.eval_node(line.args[0], inputs) & 1) != 0 {
                    self.eval_node(line.args[1], inputs) & m
                } else {
                    self.eval_node(line.args[2], inputs) & m
                }
            }
            Op::Uext => self.eval_node(line.args[0], inputs) & m,
            Op::Slice => {
                let hi: u32 = line.nums[0].parse().unwrap();
                let lo: u32 = line.nums[1].parse().unwrap();
                let v = self.eval_node(line.args[0], inputs);
                (v >> lo) & Self::mask(hi - lo + 1)
            }
            Op::Add => {
                self.eval_node(line.args[0], inputs)
                    .wrapping_add(self.eval_node(line.args[1], inputs))
                    & m
            }
            Op::Sub => {
                self.eval_node(line.args[0], inputs)
                    .wrapping_sub(self.eval_node(line.args[1], inputs))
                    & m
            }
            Op::Urem => {
                let a = self.eval_node(line.args[0], inputs);
                let b = self.eval_node(line.args[1], inputs);
                a.checked_rem(b).unwrap_or(a) & m
            }
            Op::Udiv => {
                let a = self.eval_node(line.args[0], inputs);
                let b = self.eval_node(line.args[1], inputs);
                a.checked_div(b).unwrap_or(m) & m
            }
            Op::Inc => self.eval_node(line.args[0], inputs).wrapping_add(1) & m,
            Op::Ult => u64::from(
                self.eval_node(line.args[0], inputs) < self.eval_node(line.args[1], inputs),
            ),
            Op::Ulte => u64::from(
                self.eval_node(line.args[0], inputs) <= self.eval_node(line.args[1], inputs),
            ),
            Op::Ugt => u64::from(
                self.eval_node(line.args[0], inputs) > self.eval_node(line.args[1], inputs),
            ),
            Op::Ugte => u64::from(
                self.eval_node(line.args[0], inputs) >= self.eval_node(line.args[1], inputs),
            ),
            Op::Concat => {
                let hi_v = self.eval_node(line.args[0], inputs);
                let lo_v = self.eval_node(line.args[1], inputs);
                let lo_w = self.width_of(line.args[1].unsigned_abs() as u32);
                ((hi_v << lo_w) | lo_v) & m
            }
            other => panic!("unsupported op in test evaluator: {other:?}"),
        };
        if neg {
            (!val) & m
        } else {
            val & m
        }
    }

    fn eval_bad(&self, sym: &str, inputs: &HashMap<String, u64>) -> u64 {
        let line = self
            .model
            .lines()
            .find(|l| l.op == Op::Bad && l.symbol.as_deref() == Some(sym))
            .unwrap_or_else(|| panic!("bad line `{sym}` not found"));
        self.eval_node(line.args[0], inputs) & 1
    }

    fn eval_constraints(&self, inputs: &HashMap<String, u64>) -> Vec<(Option<String>, u64)> {
        self.model
            .lines()
            .filter(|l| l.op == Op::Constraint)
            .map(|l| (l.symbol.clone(), self.eval_node(l.args[0], inputs) & 1))
            .collect()
    }

    fn step(&mut self, inputs: &HashMap<String, u64>) {
        let mut nexts = HashMap::new();
        for line in self.model.lines() {
            if line.op == Op::Next {
                let st_id = line.args[0] as u32;
                let v = self.eval_node(line.args[1], inputs);
                nexts.insert(st_id, v);
            }
        }
        for (st, v) in nexts {
            self.states.insert(st, v);
        }
    }
}

#[test]
fn multiclock_sva_unified_compiler_and_dual_liveness() {
    let sv = write_sv(
        "mc_all",
        "mc_all",
        r#"
module mc_all (
    input logic clk_a,
    input logic clk_b,
    input logic rst,
    input logic ce,
    input logic en,
    input logic req,
    input logic a,
    input logic b,
    input logic c,
    input logic ack,
    output logic qa,
    output logic qb
);
    always_ff @(posedge clk_a) begin
        if (rst) qa <= 1'b0;
        else qa <= req;
    end
    always_ff @(posedge clk_b) begin
        if (rst) qb <= 1'b0;
        else qb <= ack;
    end

    // Multiclock s_eventually (assert |->, assert |=>, assume, ranged) + disable iff
    a_mc_sev_ov: assert property (@(posedge clk_a) disable iff (rst)
        req |-> s_eventually @(posedge clk_b) ack);
    a_mc_sev_no: assert property (@(posedge clk_a) disable iff (rst)
        req |=> s_eventually @(posedge clk_b) ack);
    m_mc_sev: assume property (@(posedge clk_a) disable iff (rst)
        req |-> s_eventually @(posedge clk_b) ack);
    a_mc_sev_ranged: assert property (@(posedge clk_a) disable iff (rst)
        req |-> @(posedge clk_b) s_eventually [1:3] ack);

    // Multiclock Or, nested Delay, AnyEdge, iff, FirstMatch, procedural enable
    a_mc_or: assert property (@(posedge clk_a) disable iff (rst)
        (a or (##1 b)) |=> @(posedge clk_b) ack);
    a_mc_delay: assert property (@(posedge clk_a) disable iff (rst)
        ((a ##1 b) ##1 c) |=> @(posedge clk_b) ack);
    a_mc_anyedge: assert property (@(edge clk_a) disable iff (rst)
        req |=> @(posedge clk_b) ack);
    a_mc_iff: assert property (@(posedge clk_a iff ce) disable iff (rst)
        req |=> @(posedge clk_b) ack);
    a_mc_first_match_ok: assert property (@(posedge clk_a) disable iff (rst)
        req |=> @(posedge clk_b) first_match(a ##[1:2] ack));
    a_mc_first_match_unsup: assert property (@(posedge clk_a) disable iff (rst)
        first_match(a ##1 @(posedge clk_b) b) |=> @(posedge clk_b) ack);

    always @(posedge clk_a) begin
        if (en) begin
            a_mc_proc_en: assert property (disable iff (rst) req |=> @(posedge clk_b) ack);
        end
    end

    // Dual safety + liveness (s_until -> PropertyOutcome::Compiled { check, liveness: Some(_) })
    a_s_until: assert property (@(posedge clk_a) disable iff (rst)
        req |-> (a s_until b));
endmodule
"#,
    );

    let l = informal_svlang::lower(&Request {
        files: vec![sv],
        top: Some("mc_all".into()),
        clocks: vec![("clk_a".into(), 1, 0), ("clk_b".into(), 2, 0)],
        cover_targets: true,
        precondition_covers: true,
        properties: vec![
            (
                "cmd_mc_sev".into(),
                "assert property (@(posedge clk_a) disable iff (rst) req |=> s_eventually @(posedge clk_b) ack)"
                    .into(),
            ),
            (
                "cmd_mc_or".into(),
                "assert property (@(posedge clk_a) disable iff (rst) (a or (##1 b)) |=> @(posedge clk_b) ack)"
                    .into(),
            ),
        ],
        ..Default::default()
    });
    assert!(l.ok, "lowering failed: {:?}", l.errors);
    assert!(l.half_cycle);
    informal_ir::parse(&l.btor2).unwrap_or_else(|e| panic!("{e}\n{}", l.btor2));

    let by_name = |n: &str| {
        l.properties
            .iter()
            .find(|p| p.name == n)
            .unwrap_or_else(|| panic!("missing property `{n}` in {:?}", l.properties))
    };

    for expected_ok in [
        "mc_all.a_mc_sev_ov",
        "mc_all.a_mc_sev_no",
        "mc_all.m_mc_sev",
        "mc_all.a_mc_sev_ranged",
        "mc_all.a_mc_or",
        "mc_all.a_mc_delay",
        "mc_all.a_mc_anyedge",
        "mc_all.a_mc_iff",
        "mc_all.a_mc_first_match_ok",
        "mc_all.a_mc_proc_en",
        "mc_all.a_s_until",
        "cmd_mc_sev",
        "cmd_mc_or",
    ] {
        let p = by_name(expected_ok);
        assert_eq!(
            p.unsupported, None,
            "{expected_ok} unsupported: {:?}",
            p.unsupported
        );
        assert_eq!(p.error, None, "{expected_ok} error: {:?}", p.error);
    }

    // Multiclock `first_match` must fail closed instead of silently dropping `first_match`.
    let fm_unsup = by_name("mc_all.a_mc_first_match_unsup");
    assert!(
        fm_unsup
            .unsupported
            .as_deref()
            .is_some_and(|w| w.contains("first_match")),
        "expected fail-closed first_match diagnostic, got {:?}",
        fm_unsup.unsupported
    );

    // Pure liveness assertions and command liveness
    assert!(by_name("mc_all.a_mc_sev_ov").liveness);
    assert!(by_name("mc_all.a_mc_sev_no").liveness);
    assert!(by_name("cmd_mc_sev").liveness);

    // Dual safety + liveness (`s_until` and ranged `s_eventually [1:3]` if dual)
    let su = by_name("mc_all.a_s_until");
    assert!(su.liveness, "s_until must have liveness=true");
    assert!(su.safety, "s_until must have safety=true");
    assert!(
        btor_lines(&l.btor2, "bad")
            .iter()
            .any(|line| line.ends_with(" mc_all.a_s_until")),
        "s_until must emit a bad line"
    );
    assert!(
        btor_lines(&l.btor2, "justice")
            .iter()
            .any(|line| line.ends_with(" mc_all.a_s_until")),
        "s_until must emit a justice line"
    );

    // Multiclock `assume property (s_eventually ...)` emits a `fair` line
    assert!(
        btor_lines(&l.btor2, "fair")
            .iter()
            .any(|line| line.ends_with(" mc_all.m_mc_sev")),
        "multiclock s_eventually assumption must emit a fair line"
    );

    // Multiclock precondition covers emitted for RTL and command multiclock assertions
    let bads = btor_lines(&l.btor2, "bad");
    for pre in [
        "mc_all.a_mc_sev_ov:precondition",
        "mc_all.a_mc_or:precondition",
        "mc_all.a_mc_delay:precondition",
        "cmd_mc_or:precondition",
    ] {
        assert!(
            bads.iter().any(|line| line.ends_with(&format!(" {pre}"))),
            "missing multiclock precondition cover `{pre}` in bad lines: {bads:?}"
        );
    }
}

#[test]
fn lowered_x_sources_anyconst_and_zero_init_always_disabled() {
    let sv = write_sv(
        "xsources",
        "xsources",
        r#"
module xsources (
    input  logic       clk,
    input  logic       cg_en,
    input  logic       lat_en,
    input  logic       sel,
    input  logic [3:0] d,
    output logic [3:0] y
);
    logic [3:0] reg_uninit;
    logic [3:0] reg_init;
    logic [3:0] lat_q;
    logic [3:0] gated_q;
    logic [3:0] u_wire;
    (* anyconst *) wire [3:0] sym_k;

    initial reg_init = 4'd0;

    always_ff @(posedge clk) begin
        reg_uninit <= d;
        reg_init   <= d;
    end

    wire gclk = clk & cg_en;
    always_ff @(posedge gclk) begin
        gated_q <= d;
    end

    always_latch begin
        if (lat_en) lat_q <= d;
    end

    always_comb begin
        if (sel) y = reg_uninit ^ reg_init ^ lat_q ^ gated_q ^ sym_k ^ u_wire;
        else     y = 4'bx;
    end

    a_dummy: assert property (@(posedge clk) y == y);
endmodule
"#,
    );

    // Even if ambient shell sets SVLANG_BTOR2_ZERO_INIT=1, informal-svlang MUST keep
    // `options.zero_init = false` so uninitialized registers remain free.
    let prev_env = std::env::var_os("SVLANG_BTOR2_ZERO_INIT");
    std::env::set_var("SVLANG_BTOR2_ZERO_INIT", "1");
    let l = informal_svlang::lower(&Request {
        files: vec![sv],
        top: Some("xsources".into()),
        clocks: vec![("clk".into(), 1, 0)],
        ..Default::default()
    });
    match prev_env {
        Some(v) => std::env::set_var("SVLANG_BTOR2_ZERO_INIT", v),
        None => std::env::remove_var("SVLANG_BTOR2_ZERO_INIT"),
    }

    assert!(l.ok, "lowering failed: {:?}", l.errors);
    let model = informal_ir::parse(&l.btor2).unwrap();

    let uninit_syms: Vec<&str> = l
        .x_sources
        .uninit_states
        .iter()
        .map(|s| s.symbol.as_str())
        .collect();
    assert!(
        uninit_syms.contains(&"xsources.reg_uninit"),
        "missing uninit flop in {uninit_syms:?}"
    );
    assert!(
        uninit_syms.contains(&"xsources.lat_q"),
        "missing uninit latch with real RTL name in {uninit_syms:?}"
    );
    assert!(
        uninit_syms.contains(&"xsources.gated_q"),
        "missing uninit computed-clock flop with real RTL name in {uninit_syms:?}"
    );
    assert!(
        !uninit_syms.contains(&"xsources.reg_init"),
        "initialized reg_init must NOT be in uninit_states: {uninit_syms:?}"
    );
    assert!(
        !uninit_syms.contains(&"xsources.sym_k"),
        "anyconst sym_k must NOT be in uninit_states: {uninit_syms:?}"
    );

    // `anyconst_states` carries `sym_k` with its exact node ID & width.
    let ac = l
        .anyconst_states
        .iter()
        .find(|s| s.symbol == "xsources.sym_k")
        .unwrap_or_else(|| panic!("missing sym_k in anyconst_states: {:?}", l.anyconst_states));
    assert_eq!(ac.width, 4);
    let ac_line = model.line(ac.node).expect("anyconst node exists in model");
    assert_eq!(ac_line.op, Op::State);

    // X constant input and undriven wire are also tracked.
    assert!(
        !l.x_sources.x_const_inputs.is_empty(),
        "expected x_const_inputs for 4'bx"
    );
    assert!(
        l.x_sources
            .undriven_inputs
            .iter()
            .any(|s| s.symbol.contains("u_wire")),
        "expected u_wire in undriven_inputs: {:?}",
        l.x_sources.undriven_inputs
    );

    // Verify `reg_uninit` has NO `init` line in the Btor2 model (zero_init was forced false).
    let reg_uninit_node = l
        .x_sources
        .uninit_states
        .iter()
        .find(|s| s.symbol == "xsources.reg_uninit")
        .unwrap()
        .node;
    let has_init = model
        .lines()
        .any(|ln| ln.op == Op::Init && ln.args[0] == i64::from(reg_uninit_node));
    assert!(
        !has_init,
        "reg_uninit must NOT be zero-initialized even when SVLANG_BTOR2_ZERO_INIT=1"
    );
}

#[test]
fn inf_h6_initial_checks_preserve_branch_guards_and_use_model_step_t0() {
    let sv = write_sv(
        "inf_h6",
        "inf_h6",
        r#"
module inf_h6 (
    input  logic       clk_fast,
    input  logic       clk_slow,
    input  logic       d,
    output logic       r_fast,
    output logic       r_slow
);
    localparam logic [1:0] MODE = 2'd0;

    initial begin
        r_fast = 1'b0;
        r_slow = 1'b1;
        if (1'b0) begin
            m_dead: assume (1'b0);
        end
        a_fast_zero: assert (r_fast == 1'b0);
        case (MODE)
            2'd0: a_case0: assert (r_fast == 1'b0);
            default: m_case_dead: assume (1'b0);
        endcase
    end

    always_ff @(posedge clk_fast) r_fast <= d;
    always_ff @(posedge clk_slow) r_slow <= d;
endmodule
"#,
    );

    let l = informal_svlang::lower(&Request {
        files: vec![sv],
        top: Some("inf_h6".into()),
        clocks: vec![("clk_fast".into(), 1, 0), ("clk_slow".into(), 2, 0)],
        verify_initial_checks: true,
        ..Default::default()
    });
    assert!(l.ok, "lowering failed: {:?}", l.errors);
    let model = informal_ir::parse(&l.btor2).unwrap();

    // `_sva_init_t0` must be a model-step state: init = 1, next = const 0 directly (no clock ite).
    let t0_state = model
        .lines()
        .find(|ln| ln.op == Op::State && ln.symbol.as_deref() == Some("inf_h6._sva_init_t0"))
        .expect("_sva_init_t0 state");
    let t0_next = model
        .lines()
        .find(|ln| ln.op == Op::Next && ln.args[0] == i64::from(t0_state.id))
        .expect("_sva_init_t0 next");
    let next_rhs = model.line(t0_next.args[1] as u32).expect("next rhs node");
    assert!(
        matches!(next_rhs.op, Op::Zero | Op::Const | Op::Constd),
        "_sva_init_t0 next must be unconditional constant 0 (model_step=true), got {:?}",
        next_rhs
    );

    // Semantically verify step 0 and step 1:
    let mut ev = BtorEval::new(&model);
    let mut inp = HashMap::new();
    inp.insert("clk_fast".into(), 0);
    inp.insert("clk_slow".into(), 0);
    inp.insert("d".into(), 1);
    inp.insert("mode".into(), 0);

    // Dead branches `if (1'b0) assume(1'b0)` and `case (MODE) default: assume(1'b0)`
    // must NOT make constraints false at step 0!
    let c0 = ev.eval_constraints(&inp);
    for dead_name in ["inf_h6.m_dead", "inf_h6.m_case_dead"] {
        let dead_c = c0
            .iter()
            .find(|(sym, _)| sym.as_deref() == Some(dead_name))
            .unwrap_or_else(|| panic!("missing `{dead_name}` constraint in {c0:?}"));
        assert_eq!(
            dead_c.1, 1,
            "dead-branch `{dead_name}` must evaluate to 1 (never fire)"
        );
    }

    // At step 0, `r_fast == 0` holds, so `a_fast_zero` and `a_case0` do not fail.
    assert_eq!(ev.eval_bad("inf_h6.a_fast_zero", &inp), 0);
    assert_eq!(ev.eval_bad("inf_h6.a_case0", &inp), 0);

    // Advance to step 1: `_sva_init_t0` transitions unconditionally to 0 on step 1!
    ev.step(&inp);
    assert_eq!(
        ev.states.get(&t0_state.id).copied(),
        Some(0),
        "_sva_init_t0 must drop to 0 at model step 1 even before any slow clock edge"
    );
    // Even if `r_fast` is manually perturbed to 1 at step 1, `a_fast_zero` must NOT fire!
    let r_fast_id = model
        .lines()
        .find(|ln| ln.op == Op::State && ln.symbol.as_deref() == Some("inf_h6.r_fast"))
        .unwrap()
        .id;
    ev.states.insert(r_fast_id, 1);
    assert_eq!(ev.eval_bad("inf_h6.a_fast_zero", &inp), 0);
}

#[test]
fn inf_h6_initial_check_inside_loop_fails_closed() {
    let sv = write_sv(
        "inf_h6_loop",
        "inf_h6_loop",
        r#"
module inf_h6_loop (
    input logic clk,
    input logic [1:0] v
);
    initial begin
        for (int i = 0; i < 2; i = i + 1) begin
            a_loop: assert (v[i] == 1'b0);
        end
    end
endmodule
"#,
    );

    let l = informal_svlang::lower(&Request {
        files: vec![sv],
        top: Some("inf_h6_loop".into()),
        verify_initial_checks: true,
        ..Default::default()
    });
    assert!(
        !l.ok,
        "initial assertion inside a loop must fail closed instead of dropping the loop guard"
    );
    assert!(
        l.errors.iter().any(|e| e.contains("loop")),
        "expected loop diagnostic, got {:?}",
        l.errors
    );
}

#[test]
fn inf_m2_procedural_checker_inside_case_propagates_branch_enables() {
    let sv = write_sv(
        "inf_m2_case",
        "inf_m2_case",
        r#"
checker chk_pred (input logic clk, input logic ok);
    a_ok: assert property (@(posedge clk) ok);
endchecker

module inf_m2_case (
    input logic       clk,
    input logic [1:0] sel,
    input logic       x0,
    input logic       x1,
    input logic       xd
);
    always @(posedge clk) begin
        case (sel)
            2'd0: chk_pred u_c0 (clk, x0);
            2'd1: chk_pred u_c1 (clk, x1);
            default: chk_pred u_def (clk, xd);
        endcase
    end
endmodule
"#,
    );

    let l = informal_svlang::lower(&Request {
        files: vec![sv],
        top: Some("inf_m2_case".into()),
        ..Default::default()
    });
    assert!(l.ok, "lowering failed: {:?}", l.errors);
    let model = informal_ir::parse(&l.btor2).unwrap();

    let eval_case = |sel: u64, x0: u64, x1: u64, xd: u64| -> (u64, u64, u64) {
        let ev = BtorEval::new(&model);
        let mut inp = HashMap::new();
        inp.insert("sel".into(), sel);
        inp.insert("x0".into(), x0);
        inp.insert("x1".into(), x1);
        inp.insert("xd".into(), xd);
        (
            ev.eval_bad("inf_m2_case.u_c0.a_ok", &inp),
            ev.eval_bad("inf_m2_case.u_c1.a_ok", &inp),
            ev.eval_bad("inf_m2_case.u_def.a_ok", &inp),
        )
    };

    // sel == 0: only u_c0 is enabled!
    assert_eq!(eval_case(0, 1, 0, 0), (0, 0, 0));
    assert_eq!(eval_case(0, 0, 1, 1), (1, 0, 0));

    // sel == 1: only u_c1 is enabled!
    assert_eq!(eval_case(1, 0, 1, 0), (0, 0, 0));
    assert_eq!(eval_case(1, 1, 0, 1), (0, 1, 0));

    // sel == 2 (default): only u_def is enabled!
    assert_eq!(eval_case(2, 0, 0, 1), (0, 0, 0));
    assert_eq!(eval_case(2, 1, 1, 0), (0, 0, 1));

    // sel == 3 (default): only u_def is enabled!
    assert_eq!(eval_case(3, 0, 0, 1), (0, 0, 0));
    assert_eq!(eval_case(3, 1, 1, 0), (0, 0, 1));
}
