//! Unit and integration tests for [`super::Shell`], flavor detection,
//! completion, check mode, filelist handling, help catalog parity, and option
//! edge cases.

use super::*;

fn shell(flavor: Flavor) -> Shell {
    Shell::new(
        Session::new(
            Vec::new(),
            std::env::temp_dir().join("informal-compat-unit"),
        ),
        flavor,
    )
}

#[test]
fn completes_commands_then_properties() {
    let props = vec![
        "a_max".to_string(),
        "prove_me".to_string(),
        "a_hold".to_string(),
    ];
    assert_eq!(complete(Flavor::Jg, &props, "prov"), ["prove", "prove_me"]);
    assert_eq!(complete(Flavor::Jg, &props, "a_"), ["a_hold", "a_max"]);
    assert!(complete(Flavor::Jg, &props, "").is_empty());
    // Each flavor completes its own map only.
    assert!(complete(Flavor::Vcf, &[], "check").contains(&"check_fv".to_string()));
    assert!(!complete(Flavor::Jg, &[], "check").contains(&"check_fv".to_string()));
    assert!(command_names(Flavor::Jg).contains(&"clock"));
    assert!(!command_names(Flavor::Jg).contains(&"clock_cmd"));
}

#[test]
fn detects_flavor() {
    assert_eq!(
        detect_flavor("analyze -sv a.sv\nelaborate -top t\nprove -all"),
        Flavor::Jg
    );
    assert_eq!(
        detect_flavor("read_file -top t -format sverilog -vcs {a.sv}\ncheck_fv"),
        Flavor::Vcf
    );
}

#[test]
fn jg_properties_and_queries() {
    let sh = shell(Flavor::Jg);
    sh.eval("clock clk; reset -expression {!rst_n}").unwrap();
    sh.eval("assert -name a1 {req |-> ##1 ack}; assert {x}; cover -name c1 {done}")
        .unwrap();
    sh.eval("assert -env -name m1 {!(a && b)}").unwrap();
    assert_eq!(
        sh.eval("get_property_list -include {type assert}").unwrap(),
        "a1 assert_1"
    );
    assert_eq!(
        sh.eval("get_property_list -include {type assume}").unwrap(),
        "m1"
    );
    assert_eq!(sh.eval("get_status a1").unwrap(), "unprocessed");
    sh.eval("assert -disable a*").unwrap();
    let s = sh.session.borrow();
    assert!(!s.props[0].enabled && !s.props[1].enabled && s.props[2].enabled);
    assert_eq!(s.reset.as_deref(), Some("!rst_n"));
    assert_eq!(s.clocks[0].signal, "clk");
}

/// Check mode goes through the whole script, past every error, and
/// says per line what informal would do with it.
#[test]
fn check_mode_reports_every_line_without_running() {
    let dir = std::env::temp_dir().join(format!("informal-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("run.tcl");
    std::fs::write(
        &script,
        "# comment\n\
         analyze -sv12 $env(INFORMAL_NO_SUCH_VAR)/top.sv\n\
         elaborate -top top -loop_limit 64\n\
         clock clk\n\
         foreach p {a b} {\n\
             assert -name p_$p -frob {req |=> gnt}\n\
             assert -name q_$p {req |=> gnt}\n\
         }\n\
         check_cdc -create\n\
         prove -all -bg\n\
         include sub.tcl\n\
         set f [open written.txt w]; puts $f x; close $f\n\
         exec touch executed.txt\n\
         file delete sub.tcl\n\
         exit\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("sub.tcl"),
        "set_jg_gui_layout u.sig\ncover -name c1 {done}\n",
    )
    .unwrap();
    let sh = shell(Flavor::Jg);
    let r = sh.check(&script);
    let got: Vec<(check::Kind, u32, &str)> = r
        .findings
        .iter()
        .map(|f| (f.kind, f.line, f.command.as_str()))
        .collect();
    use check::Kind::*;
    assert_eq!(
        got,
        [
            (Tcl, 2, "analyze"),
            (Ignored, 3, "elaborate"),
            (Error, 5, "assert"),
            (Error, 5, "assert"),
            (Unknown, 9, "check_cdc"),
            (Ignored, 10, "prove"),
            (Unknown, 1, "set_jg_gui_layout"),
            (Ignored, 12, "open"),
            (Ignored, 13, "exec"),
            (Ignored, 14, "file"),
        ],
        "{}",
        r.text()
    );
    assert!(r.findings[6].file.ends_with("sub.tcl"));
    assert!(!r.clean());
    // No side effects: nothing written, executed or deleted.
    assert!(!dir.join("written.txt").exists() && !Path::new("written.txt").exists());
    assert!(!dir.join("executed.txt").exists() && !Path::new("executed.txt").exists());
    assert!(dir.join("sub.tcl").exists());
    assert_eq!(
        r.commands["assert"],
        check::Uses {
            honoured: 2,
            rejected: 2
        }
    );
    // Nothing ran: the properties exist, unprocessed; the shell is usable after.
    assert_eq!(sh.eval("get_property_list").unwrap(), "q_a q_b c1");
    assert!(!sh.session.borrow().dry_run);
}

#[test]
fn lowering_switches_are_off_until_asked_for() {
    let sh = shell(Flavor::Jg);
    assert_eq!(
        sh.eval("set_lowering").unwrap(),
        "skip_initial_checks off isunknown_is_false off"
    );
    sh.eval("set_lowering isunknown_is_false on").unwrap();
    assert_eq!(sh.eval("set_lowering isunknown_is_false").unwrap(), "on");
    assert_eq!(sh.eval("set_lowering skip_initial_checks").unwrap(), "off");
    assert!(sh.session.borrow().design.isunknown_is_false);
    sh.eval("set_lowering isunknown_is_false off").unwrap();
    assert!(!sh.session.borrow().design.isunknown_is_false);
    assert_eq!(sh.eval("set_lowering strict_isunknown").unwrap(), "off");
    sh.eval("set_lowering strict_isunknown on").unwrap();
    assert_eq!(sh.eval("set_lowering strict_isunknown").unwrap(), "on");
    assert!(sh.session.borrow().design.strict_isunknown);
    assert!(sh.eval("set_lowering").unwrap().contains("strict_isunknown on"));
    sh.eval("set_lowering strict_isunknown off").unwrap();
    assert!(!sh.session.borrow().design.strict_isunknown);
    assert_eq!(
        sh.eval("set_lowering").unwrap(),
        "skip_initial_checks off isunknown_is_false off"
    );
    let e = sh.eval("set_lowering everything on").unwrap_err();
    assert!(
        e.message.contains("unknown option everything"),
        "{}",
        e.message
    );
    let e = sh
        .eval("set_lowering skip_initial_checks maybe")
        .unwrap_err();
    assert!(e.message.contains("on or off"), "{}", e.message);
}

#[test]
fn rejects_what_it_cannot_honour() {
    let sh = shell(Flavor::Jg);
    let e = sh.eval("assert -name r_empty {   }").unwrap_err();
    assert!(e.message.contains("empty property"), "{}", e.message);
    // `implies`, `iff`, `if..else`, ranges, goto repetition, negation,
    // followed-by and aborts are taken: the front end compiles them at prove.
    sh.eval("assert -name r_imp {a implies b}").unwrap();
    sh.eval("assert -name r {a |-> ##[1:3] b}").unwrap();
    sh.eval("assert -name r_goto {a |-> b [->2]}").unwrap();
    sh.eval("assert -name r_not {not (a ##1 b)}").unwrap();
    sh.eval("assert -name r_fby {(a ##1 b) #-# c}").unwrap();
    sh.eval("assert -name r_abort {accept_on (c) (a |-> b)}")
        .unwrap();
    assert!(sh
        .session
        .borrow()
        .props
        .iter()
        .any(|p| p.name == "r" && !p.rtl));
    let e = sh.eval("prove -all -frobnicate").unwrap_err();
    assert!(e.message.contains("unsupported option -frobnicate"));
    // Truncated ignored option with arity > 0 fails cleanly instead of panicking.
    let e = sh.eval("prove -all -engine_mode").unwrap_err();
    assert!(
        e.message.contains("option -engine_mode needs 1 value(s)"),
        "{}",
        e.message
    );
    // Engine-tuning options are accepted.
    sh.eval("set_engine_mode {Ht B N}").unwrap();
    // (kept only for engines this session has: none here)
    assert!(sh.session.borrow().engine_filter.is_empty());
    // A name that matches no engine is an error, not "run them all".
    let e = sh.eval("informal::set_engines no-such-engine").unwrap_err();
    assert!(
        e.message.contains("unknown engine(s) no-such-engine"),
        "{}",
        e.message
    );
}

#[test]
fn vcf_commands_and_flavor_switch() {
    let sh = shell(Flavor::Vcf);
    sh.eval("create_clock clk -period 10; create_reset rst_n -sense low")
        .unwrap();
    sh.eval("fvassert p1 -expr {a |=> b}; fvcover c1 -expr {b}; set_fml_var fml_max_time 2H")
        .unwrap();
    assert_eq!(sh.eval("get_props -type assert").unwrap(), "p1");
    assert_eq!(sh.session.borrow().time_limit.as_secs(), 7200);
    assert_eq!(sh.session.borrow().reset.as_deref(), Some("!rst_n"));
    // jg-only commands are not visible in vcf mode, but stay reachable by namespace.
    assert!(sh.eval("prove -all").is_err());
    sh.activate(Flavor::Jg);
    assert!(sh.eval("info commands ::check_fv").unwrap().is_empty());
    assert_eq!(sh.eval("get_property_list").unwrap(), "p1 c1");
}

#[test]
fn short_names_regexp_and_small_commands() {
    let sh = shell(Flavor::Jg);
    sh.eval("assert -name a1 {x}; assert -name a2 {y}; cover -name c1 {z}")
        .unwrap();
    // Make two of them look like properties of the RTL.
    {
        let mut s = sh.session.borrow_mut();
        for (i, n) in ["top.a_never", "top.u.a_never"].iter().enumerate() {
            s.props[i].name = n.to_string();
            s.props[i].rtl = true;
        }
    }
    assert_eq!(sh.eval("get_status u.a_never").unwrap(), "unprocessed");
    let e = sh.eval("get_status a_never").unwrap_err();
    assert!(e.message.contains("ambiguous"), "{}", e.message);
    // A glob may match several.
    sh.eval("assert -disable a_n*").unwrap();
    assert!(sh.session.borrow().props[..2].iter().all(|p| !p.enabled));
    // -regexp matches anywhere in the name, as Tcl's regexp does.
    sh.eval("assert -enable -regexp {^top\\.u\\.}").unwrap();
    assert!(sh.session.borrow().props[1].enabled && !sh.session.borrow().props[0].enabled);
    assert_eq!(
        sh.eval("get_property_list -regexp -include {name a_n.*r$}")
            .unwrap(),
        "top.a_never top.u.a_never"
    );
    assert!(sh.eval("assert -regexp {x}").is_err());
    // Small commands.
    assert!(sh.eval("get_version").unwrap().starts_with("informal "));
    sh.eval("set_prove_time_limit 500ms").unwrap();
    assert_eq!(sh.session.borrow().time_limit.as_millis(), 500);
    sh.eval("set_prove_per_property_time_limit 2m").unwrap();
    assert_eq!(sh.session.borrow().time_limit.as_secs(), 120);
    sh.eval("reset -expr {!rst_n}").unwrap();
    assert_eq!(sh.session.borrow().reset.as_deref(), Some("!rst_n"));
    sh.eval("set_proofgrid_max_local_jobs 4; set_proofgrid_per_engine_max_local_jobs 2")
        .unwrap();
    let csv = sh.eval("report -csv").unwrap();
    assert!(
        csv.starts_with("property,type,status,engine,detail\n"),
        "{csv}"
    );
    assert!(csv.contains("c1,cover,unprocessed,,"), "{csv}");
    // No trace before a prove: said, not a silent nothing.
    let e = sh
        .eval("visualize -violation -property u.a_never")
        .unwrap_err();
    assert!(e.message.contains("is unprocessed"), "{}", e.message);
}

#[test]
fn filelists_defines_and_incdirs() {
    let dir = std::env::temp_dir().join(format!("informal-fl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("inc")).unwrap();
    std::fs::write(dir.join("a.sv"), "module a; endmodule\n").unwrap();
    std::fs::write(
        dir.join("files.f"),
        "// list\n+incdir+inc\n+define+W=8+FAST\na.sv\n",
    )
    .unwrap();
    let sh = shell(Flavor::Jg);
    sh.eval(&format!("analyze -sv -F {}", dir.join("files.f").display()))
        .unwrap();
    let s = sh.session.borrow();
    assert_eq!(
        s.design.files,
        [std::fs::canonicalize(dir.join("a.sv")).unwrap()]
    );
    assert_eq!(
        s.design.incdirs,
        [std::fs::canonicalize(dir.join("inc")).unwrap()]
    );
    assert_eq!(
        s.design.defines,
        [
            ("W".to_string(), Some("8".to_string())),
            ("FAST".to_string(), None)
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn filelist_resolves_dash_f_dash_c_libs_timescale_and_env() {
    let dir = std::env::temp_dir().join(format!("informal-fl-adv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sub = dir.join("sub");
    let libdir = dir.join("libs");
    let incdir = sub.join("inc");
    std::fs::create_dir_all(&incdir).unwrap();
    std::fs::create_dir_all(&libdir).unwrap();

    let lib_file = dir.join("lib_cells.sv");
    let leaf_v = libdir.join("leaf_mod.v");
    let top_sv = sub.join("top.sv");
    let sub_f = sub.join("sub.f");
    let top_f = dir.join("top.f");

    std::fs::write(&lib_file, "module lib_cell; endmodule\n").unwrap();
    std::fs::write(&leaf_v, "module leaf_mod; endmodule\n").unwrap();
    std::fs::write(
        &top_sv,
        "module top #(parameter int P = 1) (input logic clk); leaf_mod u0(); endmodule\n",
    )
    .unwrap();
    std::fs::write(
        &sub_f,
        "+incdir+inc\n+define+A=1+DROP_ME\n+undefine+DROP_ME\ntop.sv\n",
    )
    .unwrap();
    // Use env var inside top.f via `$(...)` and `${...}`, `-C`, `-f`, `-v`, `-y`, `+libext+`, `-timescale`.
    let key = format!("INFORMAL_FL_TEST_{}", std::process::id());
    std::env::set_var(&key, dir.display().to_string());
    std::fs::write(
        &top_f,
        format!(
            "-C ${key}/sub\n-f sub.f\n-v $({key})/lib_cells.sv\n-y ${key}/libs\n+libext+.v\n-timescale 1ns/1ps\n"
        ),
    )
    .unwrap();

    let sh = shell(Flavor::Jg);
    sh.eval(&format!(
        "analyze -sv09 -bbox_m {{stub_mod}} -f {}",
        top_f.display()
    ))
    .unwrap();
    {
        let s = sh.session.borrow();
        assert_eq!(s.design.files, [std::fs::canonicalize(&top_sv).unwrap()]);
        assert_eq!(s.design.incdirs, [std::fs::canonicalize(&incdir).unwrap()]);
        assert_eq!(s.design.defines, [("A".to_string(), Some("1".to_string()))]);
        assert_eq!(
            s.design.library_dirs,
            [std::fs::canonicalize(&libdir).unwrap()]
        );
        assert_eq!(
            s.design.library_files,
            [std::fs::canonicalize(&lib_file).unwrap()]
        );
        assert_eq!(s.design.library_exts, [".v"]);
        assert_eq!(s.design.timescale.as_deref(), Some("1ns/1ps"));
        assert_eq!(s.design.bbox, ["stub_mod"]);
    }

    // End-to-end elaboration resolves `leaf_mod` from `-y` / `+libext+.v`!
    sh.eval("elaborate -top top").unwrap();
    assert!(sh.session.borrow().elaborated);

    // VCF `-vcs` also uses FileList (`-F`, `-y`, `+libext+`, `-pvalue+`).
    let vcf_f = sub.join("vcf_rel.f");
    std::fs::write(&vcf_f, "top.sv\n").unwrap();
    let vcf_sh = shell(Flavor::Vcf);
    vcf_sh
        .eval(&format!(
            "read_file -top top -format sverilog -sva -vcs {{-F {} -y {} +libext+.v -pvalue+P=4}}",
            vcf_f.display(),
            libdir.display()
        ))
        .unwrap();
    {
        let s = vcf_sh.session.borrow();
        assert!(s.elaborated);
        assert_eq!(s.design.files, [std::fs::canonicalize(&top_sv).unwrap()]);
        assert_eq!(s.design.params, [("P".to_string(), "4".to_string())]);
    }

    std::env::remove_var(&key);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn help_catalog_matches_all_registered_commands() {
    use std::collections::BTreeSet;
    let expected: BTreeSet<(help::DocFlavor, &str)> = COMMON
        .iter()
        .map(|(n, _)| (help::DocFlavor::Common, *n))
        .chain(std::iter::once((help::DocFlavor::Common, "help")))
        .chain(JG.iter().map(|(n, _)| {
            let name = if *n == "clock_cmd" { "clock" } else { *n };
            (help::DocFlavor::Jg, name)
        }))
        .chain(std::iter::once((help::DocFlavor::Jg, "include")))
        .chain(VCF.iter().map(|(n, _)| (help::DocFlavor::Vcf, *n)))
        .collect();
    let documented: BTreeSet<(help::DocFlavor, &str)> = help::all_docs()
        .iter()
        .map(|d| (d.flavor, d.name))
        .collect();
    let missing: Vec<_> = expected.difference(&documented).collect();
    let extra: Vec<_> = documented.difference(&expected).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "help catalog drift: missing={missing:?}, extra={extra:?}"
    );
    assert_eq!(
        help::all_docs().len(),
        documented.len(),
        "duplicate (flavor, name) entry in COMMAND_DOCS"
    );
}

#[test]
fn interactive_help_lists_and_describes_commands() {
    let jg = shell(Flavor::Jg);
    let summary = jg.eval("help").unwrap();
    assert!(summary.contains("active flavor: jg"), "{summary}");
    assert!(summary.contains("prove"), "{summary}");
    assert!(summary.contains("check_protocol"), "{summary}");
    let apps = jg.eval("help -apps").unwrap();
    assert!(
        apps.contains("check_csr") && !apps.contains("get_version"),
        "{apps}"
    );
    let detail = jg.eval("help prove").unwrap();
    assert!(
        detail.contains("-with_proof_core") && detail.contains("check_fv"),
        "{detail}"
    );
    let jg_an = jg.eval("help analyze").unwrap();
    assert!(jg_an.contains("analyze [jg]"), "{jg_an}");
    let vcf_an = jg.eval("help vcf::analyze").unwrap();
    assert!(vcf_an.contains("analyze [vcf]"), "{vcf_an}");
    let js: serde_json::Value = serde_json::from_str(&jg.eval("help -json").unwrap()).unwrap();
    assert_eq!(js.as_array().unwrap().len(), help::all_docs().len());
    let err = jg.eval("help no_such_cmd").unwrap_err();
    assert!(err.message.contains("unknown command"), "{}", err.message);

    let vcf = shell(Flavor::Vcf);
    let vcf_sum = vcf.eval("help").unwrap();
    assert!(
        vcf_sum.contains("active flavor: vcf") && vcf_sum.contains("check_fv"),
        "{vcf_sum}"
    );
    let vcf_a = vcf.eval("help analyze").unwrap();
    assert!(vcf_a.contains("analyze [vcf]"), "{vcf_a}");
}

#[test]
fn prove_all_logs_hint_when_current_task_is_empty_but_named_task_has_properties() {
    use crate::progress::{ProveProgress, ProveSink};
    use std::sync::{Arc, Mutex};

    struct Capture(Arc<Mutex<Vec<String>>>);
    impl ProveSink for Capture {
        fn progress(&self, _: &ProveProgress) {}
        fn line(&self, text: &str, _: bool) {
            self.0.lock().unwrap().push(text.to_string());
        }
    }

    let dir = std::env::temp_dir().join(format!("informal-empty-task-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sv = dir.join("top.sv");
    std::fs::write(
        &sv,
        "module top(input logic clk, input logic rst_n, output logic y); assign y = 1'b1; endmodule\n",
    )
    .unwrap();
    let sh = shell(Flavor::Jg);
    let lines = Arc::new(Mutex::new(Vec::new()));
    sh.session.borrow_mut().sink = Some(Arc::new(Capture(lines.clone())));
    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top top; clock clk; reset -expression {{!rst_n}}",
        sv.display()
    ))
    .unwrap();
    sh.eval("task -create Protocol").unwrap();
    sh.eval("assert -task Protocol -name a_ok {y == 1'b1}")
        .unwrap();
    // `<embedded>` is still current with 0 properties
    let _ = sh.eval("prove -all").unwrap();
    let log = lines.lock().unwrap().join("\n");
    assert!(
        log.contains("current task `<embedded>` has 0 provable properties")
            && log.contains("Protocol"),
        "expected empty-task hint in session log, got: {log}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reset_non_resettable_regs_flag_parsing_and_preservation() {
    use informal_svlang::NonResettableRegs;

    let sh = shell(Flavor::Jg);
    assert_eq!(
        sh.session.borrow().non_resettable_regs,
        NonResettableRegs::X
    );

    // Combined: sets both reset expression and non_resettable_regs.
    sh.eval("reset -expression {!rst_n} -non_resettable_regs 0")
        .unwrap();
    {
        let s = sh.session.borrow();
        assert_eq!(s.reset.as_deref(), Some("!rst_n"));
        assert_eq!(s.non_resettable_regs, NonResettableRegs::Zero);
    }

    // Standalone: updates non_resettable_regs WITHOUT clobbering s.reset!
    sh.eval("reset -non_resettable_regs 1").unwrap();
    {
        let s = sh.session.borrow();
        assert_eq!(s.reset.as_deref(), Some("!rst_n"));
        assert_eq!(s.non_resettable_regs, NonResettableRegs::One);
    }

    // Case-insensitive `X` reverts to unconstrained while preserving s.reset.
    sh.eval("reset -non_resettable_regs X").unwrap();
    {
        let s = sh.session.borrow();
        assert_eq!(s.reset.as_deref(), Some("!rst_n"));
        assert_eq!(s.non_resettable_regs, NonResettableRegs::X);
    }

    // `-none -non_resettable_regs 0` clears reset and sets Zero.
    sh.eval("reset -none -non_resettable_regs 0").unwrap();
    {
        let s = sh.session.borrow();
        assert_eq!(s.reset, None);
        assert_eq!(s.non_resettable_regs, NonResettableRegs::Zero);
    }

    // Invalid value fails cleanly without mutating session state.
    let err = sh
        .eval("reset -expression {rst} -non_resettable_regs 2")
        .unwrap_err();
    assert!(
        err.message.contains("expected `0`, `1`, or `x`"),
        "{}",
        err.message
    );
    {
        let s = sh.session.borrow();
        assert_eq!(s.reset, None);
        assert_eq!(s.non_resettable_regs, NonResettableRegs::Zero);
    }

    // `clear -all` resets non_resettable_regs back to default `X`.
    sh.eval("clear -all").unwrap();
    assert_eq!(
        sh.session.borrow().non_resettable_regs,
        NonResettableRegs::X
    );
}

#[test]
fn analyze_clear_resets_all_compile_unit_state_without_leaks() {
    let dir = std::env::temp_dir().join(format!("informal-analyze-clear-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let v1 = dir.join("v1");
    let v1_inc = v1.join("inc");
    let v1_lib = v1.join("lib");
    let v2 = dir.join("v2");
    let v2_inc = v2.join("inc");
    std::fs::create_dir_all(&v1_inc).unwrap();
    std::fs::create_dir_all(&v1_lib).unwrap();
    std::fs::create_dir_all(&v2_inc).unwrap();

    let v1_lib_file = v1.join("lib_cell.sv");
    std::fs::write(&v1_lib_file, "module v1_lib_cell; endmodule\n").unwrap();
    std::fs::write(v1_lib.join("leaf_v1.v"), "module leaf_v1; endmodule\n").unwrap();
    std::fs::write(v1_inc.join("cfg.svh"), "`define CFG_VAL 4'd1\n").unwrap();
    let v1_sv = v1.join("old_top.sv");
    std::fs::write(
        &v1_sv,
        "`include \"cfg.svh\"\n\
         module sub_m(input logic a, output logic b); assign b = a; endmodule\n\
         module old_top #(parameter int P = 4) (input logic clk, input logic d, output logic [P-1:0] q);\n\
             logic s;\n\
             sub_m u_sub(.a(d), .b(s));\n\
             leaf_v1 u_leaf();\n\
             assign q = {{(P-1){1'b0}}, s};\n\
         endmodule\n",
    )
    .unwrap();
    let v1_f = v1.join("v1.f");
    std::fs::write(
        &v1_f,
        format!(
            "+incdir+{}\n+define+OLD_MACRO=1\n-y {}\n-v {}\n+libext+.v\n-timescale 1ns/1ps\n-pvalue+P=8\n{}\n",
            v1_inc.display(),
            v1_lib.display(),
            v1_lib_file.display(),
            v1_sv.display(),
        ),
    )
    .unwrap();

    std::fs::write(v2_inc.join("cfg2.svh"), "`define CFG2_VAL 2'd3\n").unwrap();
    let v2_sv = v2.join("new_top.sv");
    std::fs::write(
        &v2_sv,
        "`ifdef OLD_MACRO\n\
         THIS_MUST_NOT_COMPILE_AFTER_ANALYZE_CLEAR\n\
         `endif\n\
         `ifdef STALE_PRE_CLEAR\n\
         THIS_MUST_NOT_COMPILE_EITHER\n\
         `endif\n\
         `include \"cfg2.svh\"\n\
         module new_top #(parameter int P = 2) (input logic clk, output logic [P-1:0] y);\n\
             assign y = `CFG2_VAL;\n\
         endmodule\n",
    )
    .unwrap();
    let v2_f = v2.join("v2.f");
    std::fs::write(
        &v2_f,
        format!(
            "+incdir+{}\n+define+NEW_MACRO=2\n-top new_top\n{}\n",
            v2_inc.display(),
            v2_sv.display(),
        ),
    )
    .unwrap();

    let sh = shell(Flavor::Jg);
    // Lowering switches are session preferences and should survive `analyze -clear`.
    sh.eval("set_lowering isunknown_is_false on").unwrap();
    sh.eval(&format!(
        "analyze -sv -bbox_m {{leaf_v1}} -f {}",
        v1_f.display()
    ))
    .unwrap();
    sh.eval("elaborate -top old_top -bbox_i u_sub -bbox_mul 16 -bbox_a 32 -bbox_a_bits 256")
        .unwrap();
    {
        let s = sh.session.borrow();
        assert!(s.elaborated);
        assert!(s.elab.is_some());
        assert!(!s.design.hierarchy.is_empty());
        assert!(!s.hierarchy.is_empty());
        assert_eq!(s.design.top.as_deref(), Some("old_top"));
        assert!(!s.design.defines.is_empty());
        assert!(!s.design.incdirs.is_empty());
        assert!(!s.design.params.is_empty());
        assert_eq!(s.design.bbox_instances, ["u_sub"]);
        assert_eq!(s.design.bbox_mul, Some(16));
        assert_eq!(s.design.bbox_a, Some(32));
        assert_eq!(s.design.bbox_a_bits, Some(256));
        assert_eq!(s.design.analyze_bbox, ["leaf_v1"]);
        assert_eq!(s.design.bbox, ["leaf_v1"]);
    }

    // 1. Standalone `analyze -clear` resets every compile-unit field and elaboration cache.
    sh.eval("analyze -clear").unwrap();
    {
        let s = sh.session.borrow();
        assert!(s.design.files.is_empty());
        assert!(s.design.defines.is_empty());
        assert!(s.design.incdirs.is_empty());
        assert!(s.design.library_dirs.is_empty());
        assert!(s.design.library_files.is_empty());
        assert!(s.design.library_exts.is_empty());
        assert!(s.design.timescale.is_none());
        assert!(s.design.top.is_none());
        assert!(s.design.params.is_empty());
        assert!(s.design.analyze_bbox.is_empty());
        assert!(s.design.bbox.is_empty());
        assert!(s.design.bbox_instances.is_empty());
        assert!(s.design.bbox_mul.is_none());
        assert!(s.design.bbox_a.is_none());
        assert!(s.design.bbox_a_bits.is_none());
        assert!(s.design.hierarchy.is_empty());
        assert!(!s.elaborated);
        assert!(s.elab.is_none());
        assert!(s.hierarchy.is_empty());
        assert!(s.compiled.is_none());
        assert!(s.fast_gate.is_none());
        assert!(s.design.isunknown_is_false);
    }

    // 2. Re-populate session 1, then switch designs in a single `analyze ... -clear ...` command.
    sh.eval(&format!(
        "analyze -sv -bbox_m {{leaf_v1}} -f {}",
        v1_f.display()
    ))
    .unwrap();
    sh.eval("elaborate -top old_top -bbox_i u_sub -bbox_mul 16")
        .unwrap();
    assert_eq!(sh.session.borrow().design.top.as_deref(), Some("old_top"));

    sh.eval(&format!(
        "analyze -sv +define+STALE_PRE_CLEAR=1 -clear -sv -f {}",
        v2_f.display()
    ))
    .unwrap();
    {
        let s = sh.session.borrow();
        assert_eq!(s.design.files, [std::fs::canonicalize(&v2_sv).unwrap()]);
        assert_eq!(s.design.incdirs, [std::fs::canonicalize(&v2_inc).unwrap()]);
        assert_eq!(
            s.design.defines,
            [("NEW_MACRO".to_string(), Some("2".to_string()))]
        );
        assert_eq!(s.design.top.as_deref(), Some("new_top"));
        assert!(s.design.params.is_empty());
        assert!(s.design.analyze_bbox.is_empty());
        assert!(s.design.bbox.is_empty());
        assert!(s.design.bbox_instances.is_empty());
        assert!(s.design.bbox_mul.is_none());
        assert!(s.design.library_dirs.is_empty());
        assert!(s.design.library_files.is_empty());
        assert!(s.design.library_exts.is_empty());
        assert!(s.design.timescale.is_none());
        assert!(!s.elaborated);
        assert!(s.elab.is_none());
    }

    // Elaborating without `-top` must use `new_top` (not stale `old_top`), without stale defines or `P=8`.
    assert_eq!(sh.eval("elaborate").unwrap(), "new_top");
    assert!(sh.session.borrow().elaborated);

    // 3. Even if `analyze -clear <missing>` fails, cleared state must not retain `elaborated == true` or stale top.
    assert!(sh
        .eval(&format!(
            "analyze -clear -sv {}",
            dir.join("does_not_exist.sv").display()
        ))
        .is_err());
    {
        let s = sh.session.borrow();
        assert!(!s.elaborated);
        assert!(s.design.top.is_none());
        assert!(s.design.defines.is_empty());
        assert!(s.design.incdirs.is_empty());
        assert!(s.design.files.is_empty());
    }

    let _ = std::fs::remove_dir_all(&dir);
}
