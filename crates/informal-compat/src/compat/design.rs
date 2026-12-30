//! Design setup Tcl commands for both JasperGold (`analyze`, `elaborate`,
//! `clock`, `reset`, `clear`, `get_design_info`) and VC Formal (`read_file`,
//! `analyze`, `elaborate`, `create_clock`, `create_reset`, `set_blackbox`,
//! `set_fml_appmode`), plus shared `set_lowering`.
//!
//! # Invariants
//!
//! - Compile arguments and filelists (`-f`, `-F`, `-C`, `+incdir+`, `+define+`,
//!   `-v`, `-y`, `+libext+`, `-timescale`, `-pvalue+`) are parsed through
//!   `informal_svlang::filelist` so JG and VCF resolve paths and defines
//!   identically.
//! - Paths are canonicalized where possible so elaboration resolves sources
//!   consistently regardless of the session work directory.
//! - Any lowering relaxation or design mutation invalidates `Session::elaborated`
//!   so subsequent `elaborate` or `prove` runs never reuse stale netlists.

use super::{note, Args};
use crate::session::{glob, Clock, Session};
use informal_tcl::Value;
use std::path::{Path, PathBuf};

/// Apply VCS / Jasper style compile words (`-f`, `-F`, `-C`, `+incdir+`,
/// `+define+`, `+undefine+`, `-v`, `-y`, `+libext+`, `-timescale`, `-G`,
/// `-pvalue+`, `$VAR` expansion) using `svlang::source::FileList`.
fn apply_compile_words(s: &mut Session, words: &[String]) -> Result<(), String> {
    let normalized: Vec<String> = words
        .iter()
        .map(|w| {
            if w == "-file" {
                "-f".to_string()
            } else {
                w.clone()
            }
        })
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let fl = informal_svlang::filelist::parse_filelist_args(&normalized, &cwd);
    let is_missing_diag = |msg: &str| {
        msg.contains("not found:")
            || msg.contains("is not a directory:")
            || msg.starts_with("cannot read file list ")
            || msg.starts_with("undefined variable ")
    };
    for d in &fl.diagnostics {
        if d.severity == informal_svlang::filelist::FileListSeverity::Error {
            if s.dry_run && is_missing_diag(&d.message) {
                continue;
            }
            return Err(if d.origin.file.is_some() {
                format!("{}: {}", d.origin, d.message)
            } else {
                d.message.clone()
            });
        }
    }
    // Absolute paths, so that files resolve the same from the work directory.
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    for item in &fl.include_dirs {
        s.design.incdirs.push(canon(&item.value));
    }
    for item in &fl.defines {
        s.design.defines.push(item.value.clone());
    }
    for u in &fl.undefines {
        s.design.defines.retain(|(k, _)| k != &u.value);
    }
    for item in &fl.library_dirs {
        s.design.library_dirs.push(canon(&item.value));
    }
    for item in &fl.library_files {
        s.design.library_files.push(canon(&item.value));
    }
    for ext in &fl.library_exts {
        if !s.design.library_exts.contains(ext) {
            s.design.library_exts.push(ext.clone());
        }
    }
    if let Some(ts) = &fl.timescale {
        s.design.timescale = Some(ts.value.clone());
    }
    for item in &fl.param_overrides {
        s.design.params.push(item.value.clone());
    }
    if s.design.top.is_none() {
        if let Some(t) = fl.top.last() {
            s.design.top = Some(t.value.clone());
        }
    }
    for item in &fl.sources {
        s.design.files.push(canon(&item.value));
    }
    s.elaborated = false;
    s.compiled = None;
    s.fast_gate = None;
    s.lp.invalidate_design();
    Ok(())
}

pub(super) fn set_lowering(s: &mut Session, a: &[String]) -> Result<Value, String> {
    // informal's own: constructs the front end reports as unsupported
    // unless the user says to leave them out. Nothing is on by default.
    let state = |on: bool| if on { "on" } else { "off" };
    let Some(name) = a.get(1) else {
        let mut msg = format!(
            "skip_initial_checks {} isunknown_is_false {}",
            state(s.design.skip_initial_checks),
            state(s.design.isunknown_is_false)
        );
        if s.design.verify_initial_checks {
            msg.push_str(" verify_initial_checks on");
        }
        if s.design.strict_isunknown {
            msg.push_str(" strict_isunknown on");
        }
        if s.design.strict_case_eq {
            msg.push_str(" strict_case_eq on");
        }
        if s.blast_max_bits != Some(informal_svlang::BLAST_MAX_BITS) {
            match s.blast_max_bits {
                Some(n) => msg.push_str(&format!(" blast_max_bits {n}")),
                None => msg.push_str(" blast_max_bits off"),
            }
        }
        if !s.async_progress {
            msg.push_str(" async_progress off");
        }
        if !s.transparent_async_reset {
            msg.push_str(" transparent_async_reset off");
        }
        return Ok(Value::from(msg));
    };
    if name == "blast_max_bits" {
        match a.get(2).map(String::as_str) {
            None => {
                return Ok(Value::from(match s.blast_max_bits {
                    Some(n) => n.to_string(),
                    None => "off".to_string(),
                }));
            }
            Some("off" | "none" | "0") => s.blast_max_bits = None,
            Some(v) => {
                let n = v.parse::<usize>().ok().filter(|&n| n >= 1).ok_or_else(|| {
                    format!("set_lowering blast_max_bits: positive bit budget or off, not `{v}`")
                })?;
                s.blast_max_bits = Some(n);
            }
        }
        s.lp.invalidate_formal_waivers();
        return Ok(().into());
    }
    if name == "async_progress" {
        match a.get(2).map(String::as_str) {
            Some("on") => s.async_progress = true,
            Some("off") => s.async_progress = false,
            None => return Ok(Value::from(state(s.async_progress))),
            Some(v) => return Err(format!("set_lowering async_progress: on or off, not `{v}`")),
        }
        s.lp.invalidate_formal_waivers();
        return Ok(().into());
    }
    if name == "transparent_async_reset" {
        match a.get(2).map(String::as_str) {
            Some("on") => s.transparent_async_reset = true,
            Some("off") => s.transparent_async_reset = false,
            None => return Ok(Value::from(state(s.transparent_async_reset))),
            Some(v) => {
                return Err(format!(
                    "set_lowering transparent_async_reset: on or off, not `{v}`"
                ))
            }
        }
        s.lp.invalidate_formal_waivers();
        return Ok(().into());
    }
    let option = match name.as_str() {
        "skip_initial_checks" => &mut s.design.skip_initial_checks,
        "verify_initial_checks" => &mut s.design.verify_initial_checks,
        "isunknown_is_false" => &mut s.design.isunknown_is_false,
        "strict_isunknown" => &mut s.design.strict_isunknown,
        "strict_case_eq" => &mut s.design.strict_case_eq,
        _ => {
            return Err(format!(
            "set_lowering: unknown option {name}; options: skip_initial_checks, verify_initial_checks, isunknown_is_false, strict_isunknown, strict_case_eq, blast_max_bits, async_progress, transparent_async_reset"
        ))
        }
    };
    match a.get(2).map(String::as_str) {
        Some("on") => *option = true,
        Some("off") => *option = false,
        None => return Ok(Value::from(state(*option))),
        Some(v) => return Err(format!("set_lowering {name}: on or off, not `{v}`")),
    }
    // The design is read again with the new setting at the next
    // elaborate or prove.
    s.elaborated = false;
    s.compiled = None;
    s.fast_gate = None;
    s.lp.invalidate_design();
    Ok(().into())
}

pub(super) fn clear(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(a, &[("-all", 0)], &[])?;
    let _ = a.flag("-all");
    s.clear();
    Ok(().into())
}

pub(super) fn jg_analyze(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let langs = [
        "-sv", "-sv09", "-sv12", "-sv17", "-sv2009", "-sv2012", "-sv2017", "-v2k", "-verilog",
        "-sva", "-v95",
    ];
    let mut words = Vec::new();
    let mut i = 1;
    while i < a.len() {
        let w = a[i].as_str();
        if langs.contains(&w) {
        } else if w.starts_with("-vhdl") {
            return Err("analyze: VHDL is not supported yet".into());
        } else if w == "-bbox_m" {
            let mods = a.get(i + 1).ok_or("analyze: -bbox_m needs a module name")?;
            for m in mods.split_whitespace() {
                if !s.design.analyze_bbox.iter().any(|x| x == m) {
                    s.design.analyze_bbox.push(m.to_string());
                }
                if !s.design.bbox.iter().any(|x| x == m) {
                    s.design.bbox.push(m.to_string());
                }
            }
            s.compiled = None;
            s.fast_gate = None;
            s.lp.invalidate_design();
            i += 1;
        } else if w == "-lib" || w == "-L" {
            note(&format!(
                "analyze: ignoring {w} {}",
                a.get(i + 1).map_or("", |x| x)
            ));
            i += 1;
        } else if w == "-clear" {
            s.design.files.clear();
            s.design.defines.clear();
            s.design.incdirs.clear();
            s.design.library_dirs.clear();
            s.design.library_files.clear();
            s.design.library_exts.clear();
            s.design.timescale = None;
            s.design.top = None;
            s.design.params.clear();
            s.design.analyze_bbox.clear();
            s.design.bbox.clear();
            s.design.bbox_instances.clear();
            s.design.bbox_mul = None;
            s.design.bbox_a = None;
            s.design.bbox_a_bits = None;
            s.design.hierarchy.clear();
            s.elaborated = false;
            s.elab = None;
            s.hierarchy.clear();
            s.compiled = None;
            s.fast_gate = None;
            s.lp.invalidate_design();
            words.clear();
        } else {
            words.push(a[i].clone());
        }
        i += 1;
    }
    apply_compile_words(s, &words)?;
    Ok(().into())
}

pub(super) fn jg_elaborate(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[
            ("-top", 1),
            ("-parameter", 2),
            ("-param", 2),
            ("-bbox_m", 1),
            ("-bbox_i", 1),
            ("-bbox_mul", 1),
            ("-bbox_a", 1),
            ("-bbox_a_bits", 1),
            ("-disable_auto_bbox", 0),
            ("-create_related_covers", 1),
            ("-no_preconditions", 0),
        ],
        &[
            ("-loop_limit", 1),
            ("-multiple_tops", 0),
            ("-extract_covergroup", 0),
            ("-x_value", 1),
            ("-auto_hr_info", 0),
        ],
    )?;
    for p in a.all("-parameter").chain(a.all("-param")) {
        s.design.params.push((p[0].clone(), p[1].clone()));
    }
    // The black boxes of this elaboration (each option takes a name or
    // a list, and may repeat), combined with any `analyze -bbox_m`.
    let list = |o: &str| -> Vec<String> {
        a.all(o)
            .flat_map(|v| {
                v[0].split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    // Precondition covers are made for every proven assertion unless
    // this elaboration asks for none; witness covers run when asked.
    if a.flag("-no_preconditions") {
        s.preconditions = false;
    }
    for kinds in a.all("-create_related_covers") {
        for k in kinds[0].split_whitespace() {
            match k {
                "precondition" => s.preconditions = true,
                "witness" => s.witnesses = true,
                _ => {
                    return Err(format!(
                        "elaborate -create_related_covers: precondition or witness, not `{k}`"
                    ))
                }
            }
        }
    }
    if a.flag("-disable_auto_bbox") {
        s.design.bbox_mul = None;
        s.design.bbox_a = None;
        s.design.bbox_a_bits = None;
    }
    if let Some(v) = a.val("-bbox_mul") {
        let n = v.parse::<u32>().ok().filter(|&n| n >= 1).ok_or_else(|| {
            format!("elaborate -bbox_mul: positive bit width expected, not `{v}`")
        })?;
        s.design.bbox_mul = Some(n);
    }
    if let Some(v) = a.val("-bbox_a") {
        let n =
            v.parse::<usize>().ok().filter(|&n| n >= 1).ok_or_else(|| {
                format!("elaborate -bbox_a: positive word count expected, not `{v}`")
            })?;
        s.design.bbox_a = Some(n);
    }
    if let Some(v) = a.val("-bbox_a_bits") {
        let n = v.parse::<usize>().ok().filter(|&n| n >= 1).ok_or_else(|| {
            format!("elaborate -bbox_a_bits: positive bit count expected, not `{v}`")
        })?;
        s.design.bbox_a_bits = Some(n);
    }
    let mut bbox = s.design.analyze_bbox.clone();
    for m in list("-bbox_m") {
        if !bbox.contains(&m) {
            bbox.push(m);
        }
    }
    s.design.bbox = bbox;
    s.design.bbox_instances = list("-bbox_i");
    s.elaborate(a.val("-top").map(String::from))
        .map_err(|e| format!("{e:#}"))?;
    Ok(s.design.top.clone().unwrap_or_default().into())
}

pub(super) fn clock_cmd(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[
            ("-both_edges", 0),
            ("-none", 0),
            ("-clear", 0),
            ("-async", 0),
            ("-free", 0),
            ("-factor", 1),
            ("-phase", 1),
        ],
        &[("-infer", 0)],
    )?;
    if a.flag("-none") || a.flag("-clear") {
        s.clocks.clear();
        s.clock_periods.clear();
        s.async_clock_groups.clear();
        return Ok(().into());
    }
    if a.flag("-async") || a.flag("-free") {
        let mut sigs: Vec<String> = Vec::new();
        for tok in a.pos.iter().flat_map(|w| w.split_whitespace()) {
            if !sigs.iter().any(|x| x == tok) {
                sigs.push(tok.to_string());
            }
        }
        if sigs.is_empty() {
            return Err("clock -async: at least one clock signal required".into());
        }
        let old_clocks = s.clocks.clone();
        let old_periods = s.clock_periods.clone();
        let old_async = s.async_clock_groups.clone();
        for g in &mut s.async_clock_groups {
            g.retain(|c| !sigs.iter().any(|x| x == c));
        }
        s.async_clock_groups.retain(|g| !g.is_empty());
        s.async_clock_groups.push(sigs.clone());
        for sig in &sigs {
            s.clock_periods.remove(sig);
            if let Some(existing) = s.clocks.iter_mut().find(|c| &c.signal == sig) {
                existing.factor = 1;
                existing.phase = 0;
            } else {
                s.clocks.push(Clock {
                    signal: sig.clone(),
                    edge: "posedge",
                    factor: 1,
                    phase: 0,
                });
            }
        }
        if let Err(e) = s.check_reset_and_clocks() {
            s.clocks = old_clocks;
            s.clock_periods = old_periods;
            s.async_clock_groups = old_async;
            return Err(e);
        }
        return Ok(().into());
    }
    if a.flag("-both_edges") {
        note("clock: -both_edges is not needed; a design that uses both edges is modelled with two steps per cycle");
    }
    let number = |o: &str, least: u32| -> Result<Option<u32>, String> {
        match a.val(o) {
            None => Ok(None),
            Some(v) => match v.parse::<u32>() {
                Ok(n) if n >= least && n <= 4096 => Ok(Some(n)),
                _ => Err(format!(
                    "clock: {o} takes a whole number from {least} to 4096, not `{v}`"
                )),
            },
        }
    };
    let factor = number("-factor", 1)?.unwrap_or(1);
    let phase = number("-phase", 0)?.unwrap_or(0);
    let old_clocks = s.clocks.clone();
    let old_periods = s.clock_periods.clone();
    let old_async = s.async_clock_groups.clone();
    for sig in &a.pos {
        // Declaring a deterministic clock replaces its ratio and removes it from async groups.
        s.clocks.retain(|c| &c.signal != sig);
        s.clock_periods.remove(sig);
        for g in &mut s.async_clock_groups {
            g.retain(|c| c != sig);
        }
        s.async_clock_groups.retain(|g| !g.is_empty());
        s.clocks.push(Clock {
            signal: sig.clone(),
            edge: "posedge",
            factor,
            phase,
        });
    }
    if let Err(e) = s.check_reset_and_clocks() {
        s.clocks = old_clocks;
        s.clock_periods = old_periods;
        s.async_clock_groups = old_async;
        return Err(e);
    }
    if s.clocks.len() > 1 {
        note("clock: several clocks; aligned single-edge clocks compress onto their active-edge grid, otherwise one step per half period of a -factor 1 clock");
    }
    Ok(().into())
}

pub(super) fn reset(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[
            ("-expression", 1),
            ("-expr", 1),
            ("-none", 0),
            ("-non_resettable_regs", 1),
        ],
        &[("-analyze_only", 0)],
    )?;
    let old_reset = s.reset.clone();
    let old_nr = s.non_resettable_regs;
    let nr_opt = match a.val("-non_resettable_regs") {
        Some(raw) => Some(informal_svlang::NonResettableRegs::parse(raw)?),
        None => None,
    };
    let has_reset_arg =
        a.flag("-none") || a.val("-expression").or(a.val("-expr")).is_some() || !a.pos.is_empty();
    if !has_reset_arg && nr_opt.is_none() {
        return Ok(s.reset.clone().unwrap_or_default().into());
    }
    if has_reset_arg {
        s.reset = if a.flag("-none") {
            None
        } else if let Some(e) = a.val("-expression").or(a.val("-expr")) {
            Some(e.to_string())
        } else {
            Some(a.pos.join(" "))
        };
    }
    if let Some(nr) = nr_opt {
        s.non_resettable_regs = nr;
    }
    if let Err(e) = s.check_reset_and_clocks() {
        s.reset = old_reset;
        s.non_resettable_regs = old_nr;
        return Err(e);
    }
    s.lp.invalidate_formal_waivers();
    Ok(().into())
}

/// `get_design_info [-json] [-list instance|memory|clock|reset [-filter P
/// [-regexp]]]`: the design's counts and the current task's model size
/// (stats.rs). The table by default, JSON with `-json`, names with `-list`.
pub(super) fn get_design_info(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[("-json", 0), ("-list", 1), ("-filter", 1), ("-regexp", 0)],
        &[("-verbosity", 1), ("-silent", 0)],
    )?;
    if s.dry_run {
        return Ok(().into());
    }
    if let Some(what) = a.val("-list") {
        let d = s.elab.as_ref().ok_or("get_design_info: elaborate first")?;
        let stats = d.stats.clone().unwrap_or_default();
        let names: Vec<String> = match what {
            "instance" | "instances" => d.instances.iter().map(|i| i.path.clone()).collect(),
            "memory" | "memories" => stats.memories.iter().map(|m| m.name.clone()).collect(),
            "clock" | "clocks" => stats.clocks.iter().map(|c| c.signal.clone()).collect(),
            "reset" | "resets" => stats.resets.iter().map(|r| r.signal.clone()).collect(),
            other => {
                return Err(format!(
                "get_design_info -list {other}: not supported yet (instance, memory, clock, reset)"
            ))
            }
        };
        let keep = |n: &str| -> Result<bool, String> {
            match (a.val("-filter"), a.flag("-regexp")) {
                (None, _) => Ok(true),
                (Some(f), true) => regex::Regex::new(f)
                    .map(|re| re.is_match(n))
                    .map_err(|e| format!("get_design_info: bad regular expression `{f}`: {e}")),
                (Some(f), false) => Ok(glob(f, n)),
            }
        };
        let mut out = Vec::new();
        for n in names {
            if keep(&n)? {
                out.push(n);
            }
        }
        return Ok(Value::List(out));
    }
    let info = s.design_info();
    if a.flag("-json") {
        return serde_json::to_string_pretty(&info)
            .map(Value::from)
            .map_err(|e| e.to_string());
    }
    let text = info.text();
    print!("{text}");
    Ok(text.into())
}

// Before `elaborate` / `read_file`: the black boxes of the design.
pub(super) fn set_blackbox(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(a, &[("-designs", 1), ("-cells", 1), ("-clear", 0)], &[])?;
    if a.flag("-clear") {
        s.design.bbox.clear();
        s.design.bbox_instances.clear();
    }
    let list = |o: &str| -> Vec<String> {
        a.all(o)
            .flat_map(|v| {
                v[0].split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    s.design.bbox.extend(list("-designs"));
    s.design.bbox_instances.extend(list("-cells"));
    s.compiled = None;
    s.fast_gate = None;
    s.lp.invalidate_design();
    if s.elaborated {
        note("set_blackbox: takes effect at the next elaborate / read_file");
    }
    Ok(().into())
}

pub(super) fn set_fml_appmode(_: &mut Session, a: &[String]) -> Result<Value, String> {
    match a.get(1).map(String::as_str) {
        Some("FPV") | Some("fpv") => Ok(().into()),
        Some(m) => Err(format!(
            "set_fml_appmode: only FPV is supported yet (got {m})"
        )),
        None => Ok("FPV".into()),
    }
}

pub(super) fn vcf_read_file(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[
            ("-top", 1),
            ("-format", 1),
            ("-sva", 0),
            ("-vcs", 1),
            ("-define", 1),
            ("-parameters", 1),
        ],
        &[("-cov", 1), ("-inject_fault", 1), ("-work", 1)],
    )?;
    vcf_format(&a)?;
    vcf_compile(s, &a)?;
    vcf_parameters(s, &a, false)?;
    s.elaborate(a.val("-top").map(String::from))
        .map_err(|e| format!("{e:#}"))?;
    Ok(s.design.top.clone().unwrap_or_default().into())
}

pub(super) fn vcf_analyze(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[("-format", 1), ("-vcs", 1), ("-define", 1)],
        &[("-library", 1), ("-work", 1)],
    )?;
    vcf_format(&a)?;
    vcf_compile(s, &a)?;
    Ok(().into())
}

pub(super) fn vcf_elaborate(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[("-sva", 0), ("-vcs", 1), ("-parameters", 1)],
        &[("-cov", 1), ("-work", 1), ("-library", 1)],
    )?;
    vcf_parameters(s, &a, true)?;
    s.elaborate(a.pos.first().cloned())
        .map_err(|e| format!("{e:#}"))?;
    Ok(s.design.top.clone().unwrap_or_default().into())
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn normalize_clock_periods(
    clocks: &mut [Clock],
    periods: &std::collections::BTreeMap<String, f64>,
) -> Result<(), String> {
    let entries: Vec<(usize, f64)> = clocks
        .iter()
        .enumerate()
        .filter_map(|(i, c)| periods.get(&c.signal).copied().map(|p| (i, p)))
        .collect();
    if entries.is_empty() {
        return Ok(());
    }
    if entries.len() == 1 {
        clocks[entries[0].0].factor = 1;
        return Ok(());
    }
    let min_p = entries
        .iter()
        .map(|&(_, p)| p)
        .fold(f64::INFINITY, f64::min);
    let ratios: Vec<f64> = entries.iter().map(|&(_, p)| p / min_p).collect();
    for m in 1u64..=4096 {
        let mut ints = Vec::with_capacity(ratios.len());
        let mut exact = true;
        for &r in &ratios {
            let v = r * (m as f64);
            let k = v.round();
            if !k.is_finite() || k < 1.0 || (v - k).abs() > 1e-6 * v.max(1.0) {
                exact = false;
                break;
            }
            ints.push(k as u64);
        }
        if exact {
            let g = ints.iter().copied().fold(0u64, gcd_u64);
            if g > 0 && ints.iter().all(|&k| k / g <= 4096) {
                for (&(idx, _), &k) in entries.iter().zip(&ints) {
                    clocks[idx].factor = (k / g).max(1) as u32;
                }
                return Ok(());
            }
        }
    }
    Err(
        "create_clock: clock periods do not form an exact integer ratio within factor 4096 (use `clock -async` for unrelated/asynchronous clocks)"
            .to_string(),
    )
}

pub(super) fn create_clock(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(a, &[("-period", 1), ("-initial", 1)], &[("-name", 1)])?;
    let sig = a.pos.first().ok_or("create_clock: clock signal required")?;
    let period = match a.val("-period") {
        None => None,
        Some(raw) => {
            let p = raw
                .parse::<f64>()
                .ok()
                .filter(|p| p.is_finite() && *p > 0.0)
                .ok_or_else(|| {
                    format!("create_clock: -period requires a positive number, not `{raw}`")
                })?;
            Some(p)
        }
    };
    let old_clocks = s.clocks.clone();
    let old_periods = s.clock_periods.clone();
    let old_async = s.async_clock_groups.clone();
    s.clocks.retain(|c| &c.signal != sig);
    for g in &mut s.async_clock_groups {
        g.retain(|c| c != sig);
    }
    s.async_clock_groups.retain(|g| !g.is_empty());
    s.clocks.push(Clock {
        signal: sig.clone(),
        edge: "posedge",
        factor: 1,
        phase: 0,
    });
    if let Some(p) = period {
        s.clock_periods.insert(sig.clone(), p);
    } else {
        s.clock_periods.remove(sig);
    }
    if let Err(e) = normalize_clock_periods(&mut s.clocks, &s.clock_periods)
        .and_then(|()| s.check_reset_and_clocks())
    {
        s.clocks = old_clocks;
        s.clock_periods = old_periods;
        s.async_clock_groups = old_async;
        return Err(e);
    }
    Ok(().into())
}

pub(super) fn create_reset(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let a = Args::parse(
        a,
        &[("-sense", 1), ("-low", 0), ("-high", 0)],
        &[("-name", 1)],
    )?;
    let sig = a.pos.first().ok_or("create_reset: reset signal required")?;
    let low = a.flag("-low") || a.val("-sense") == Some("low");
    s.reset = Some(if low { format!("!{sig}") } else { sig.clone() });
    s.lp.invalidate_formal_waivers();
    Ok(().into())
}

fn vcf_format(a: &Args) -> Result<(), String> {
    match a.val("-format") {
        None | Some("sverilog") | Some("verilog") => Ok(()),
        Some(f) => Err(format!("{}: format {f} is not supported yet", a.cmd)),
    }
}

fn vcf_compile(s: &mut Session, a: &Args) -> Result<(), String> {
    let mut words: Vec<String> = a
        .pos
        .iter()
        .flat_map(|w| w.split_whitespace().map(String::from))
        .collect();
    if let Some(v) = a.val("-vcs") {
        words.extend(v.split_whitespace().map(String::from));
    }
    for d in a.all("-define") {
        for w in d[0].split_whitespace() {
            words.push(format!("+define+{w}"));
        }
    }
    apply_compile_words(s, &words)
}

fn vcf_parameters(s: &mut Session, a: &Args, read_vcs_params: bool) -> Result<(), String> {
    if read_vcs_params {
        if let Some(v) = a.val("-vcs") {
            for w in v.split_whitespace() {
                if let Some(p) = w.strip_prefix("-pvalue+") {
                    if let Some((k, val)) = p.split_once('=') {
                        s.design.params.push((k.to_string(), val.to_string()));
                    }
                }
            }
        }
    }
    for spec in a.all("-parameters") {
        for item in spec[0]
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|w| !w.is_empty())
        {
            let (k, val) = item.split_once('=').ok_or_else(|| {
                format!("{}: -parameters expects NAME=VALUE, got `{item}`", a.cmd)
            })?;
            s.design.params.push((k.to_string(), val.to_string()));
        }
    }
    Ok(())
}
