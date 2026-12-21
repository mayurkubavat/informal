//! Tcl command sets that let existing JasperGold (`jg`) and VC Formal
//! (`vcf`) FPV scripts run unchanged on informal.
//!
//! Both flavors drive the same [`Session`]. Each flavor's commands are
//! defined under its namespace (`jg::analyze`, `vcf::check_fv`) and the
//! active flavor's are also imported at global level, so a script calls
//! them by their usual names. The two tools disagree on `analyze` and
//! `elaborate`, which is why one flavor is active at a time.
//!
//! Options that only tune the vendor engines or GUI are accepted and
//! ignored with a note; options that would change the meaning of a check
//! and are not implemented are errors, so a migrated script never passes
//! silently on a different setup.

pub(super) use crate::session::glob;
use crate::session::{Kind, Session, Status};
use informal_tcl::{Interp, TclError, Value};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

mod apps;
mod args;
pub mod check;
mod design;
pub mod help;
mod lp;
mod props;
mod prove_cmd;
mod sdc_overlay;
mod tasks;
#[cfg(test)]
mod tests;

use args::{expand_env, note, Args};

/// Active vendor Tcl compatibility flavor imported into the global namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// JasperGold-style commands (`analyze`, `elaborate`, `clock`, `assert`, `prove`, ...).
    Jg,
    /// VC Formal-style commands (`read_file`, `create_clock`, `fvassert`, `check_fv`, ...).
    Vcf,
}

impl Flavor {
    /// Parse a CLI or configuration flavor name (`"jg"`, `"jasper"`, `"jaspergold"`,
    /// `"vcf"`, `"vcformal"`, `"vc_formal"`).
    pub fn parse(s: &str) -> Option<Flavor> {
        match s {
            "jg" | "jasper" | "jaspergold" => Some(Flavor::Jg),
            "vcf" | "vcformal" | "vc_formal" => Some(Flavor::Vcf),
            _ => None,
        }
    }

    fn ns(self) -> &'static str {
        match self {
            Flavor::Jg => "jg",
            Flavor::Vcf => "vcf",
        }
    }
}

/// Pick the flavor a script was written for from the commands it uses.
pub fn detect_flavor(script: &str) -> Flavor {
    const VCF: &[&str] = &[
        "read_file",
        "create_clock",
        "create_reset",
        "fvassert",
        "fvassume",
        "fvcover",
        "check_fv",
        "report_fv",
        "set_fml_appmode",
        "set_fml_var",
        "sim_run",
        "get_props",
    ];
    let vcf = script.lines().any(|l| {
        let first = l.split_whitespace().next().unwrap_or("");
        VCF.contains(&first)
    });
    if vcf {
        Flavor::Vcf
    } else {
        Flavor::Jg
    }
}

type Shared = Rc<RefCell<Session>>;
type Body = fn(&mut Session, &[String]) -> Result<Value, String>;

/// A Tcl interpreter with one flavor's commands bound to a session.
pub struct Shell {
    /// Underlying Tcl interpreter hosting `::informal`, `::jg`, and `::vcf` namespaces.
    pub interp: Interp,
    /// Shared mutable handle to the backing FPV [`Session`].
    pub session: Shared,
    /// Initial compatibility flavor passed to [`Shell::new`].
    pub flavor: Flavor,
    active_flavor: Rc<Cell<Flavor>>,
}

impl Shell {
    /// Create a new compatibility Tcl shell bound to `session` and activate `flavor`.
    pub fn new(session: Session, flavor: Flavor) -> Self {
        let interp = Interp::new();
        let session = Rc::new(RefCell::new(session));
        let active_flavor = Rc::new(Cell::new(flavor));
        // Tcl's own `clock` is kept as `::informal::tcl_clock`; jg's `clock`
        // forwards Tcl subcommands (`clock seconds`) to it.
        interp
            .eval("namespace eval ::informal {}; rename ::clock ::informal::tcl_clock; namespace eval ::jg {}; namespace eval ::vcf {}")
            .expect("Tcl setup");
        let bind = |ns: &str, name: &str, f: Body| {
            let s = session.clone();
            interp.register(
                &format!("::{ns}::{name}"),
                Box::new(move |args| {
                    let mut sess = s.try_borrow_mut().map_err(|_| "session busy".to_string())?;
                    let r = f(&mut sess, args);
                    if !sess.dry_run {
                        return r;
                    }
                    // Check mode: record the outcome and carry on, so one
                    // rejected command does not hide the ones after it.
                    let name = args[0].rsplit("::").next().unwrap_or(&args[0]);
                    check::used(name, r.is_ok());
                    r.or_else(|e| {
                        check::finding(check::Kind::Error, name, &e);
                        Ok(Value::Str(String::new()))
                    })
                }),
            );
        };
        for (name, f) in COMMON {
            bind("informal", name, *f);
            bind("jg", name, *f);
            bind("vcf", name, *f);
        }
        for ns in ["informal", "jg", "vcf"] {
            let s = session.clone();
            let af = active_flavor.clone();
            interp.register(
                &format!("::{ns}::help"),
                Box::new(move |args| {
                    let sess = s.try_borrow().map_err(|_| "session busy".to_string())?;
                    let r = help::eval_help(args, af.get()).map(Value::Str);
                    if !sess.dry_run {
                        return r;
                    }
                    check::used("help", r.is_ok());
                    r.or_else(|e| {
                        check::finding(check::Kind::Error, "help", &e);
                        Ok(Value::Str(String::new()))
                    })
                }),
            );
        }
        for (name, f) in JG {
            bind("jg", name, *f);
        }
        for (name, f) in VCF {
            bind("vcf", name, *f);
        }
        interp
            .eval(
                r#"
proc ::jg::include {file} { uplevel #0 [list source $file] }
proc ::jg::clock {args} {
    if {[llength $args] && [lindex $args 0] in {seconds milliseconds microseconds clicks format scan add}} {
        return [::informal::tcl_clock {*}$args]
    }
    ::jg::clock_cmd {*}$args
}
namespace eval ::jg { namespace export * }
namespace eval ::vcf { namespace export * }
"#,
            )
            .expect("Tcl setup");
        let shell = Shell {
            interp,
            session,
            flavor,
            active_flavor,
        };
        shell.activate(flavor);
        shell
    }

    /// Import a flavor's commands at global level (the other's go away).
    pub fn activate(&self, flavor: Flavor) {
        self.active_flavor.set(flavor);
        let names: Vec<&str> = COMMON
            .iter()
            .map(|c| c.0)
            .chain(JG.iter().map(|c| c.0))
            .chain(VCF.iter().map(|c| c.0))
            .chain(["include", "clock", "help"])
            .collect();
        for n in names {
            // Only remove global commands we imported (never Tcl builtins).
            let _ = self.interp.eval(&format!(
                "if {{[namespace origin ::{n}] ne {{::{n}}}}} {{ rename ::{n} {{}} }}"
            ));
        }
        self.interp
            .eval(&format!(
                "namespace eval :: {{ namespace import -force ::{}::* }}",
                flavor.ns()
            ))
            .expect("import flavor");
        self.interp.set_var("informal_flavor", flavor.ns());
    }

    /// Check mode: run `script` without elaborating or proving, and report
    /// per command what would be honoured, ignored or rejected. The script
    /// is evaluated one top-level command at a time, so an error does not
    /// stop the check; `source` / `include` are followed the same way.
    pub fn check(&self, script: &Path) -> check::Report {
        self.session.borrow_mut().dry_run = true;
        check::start();
        let reg = |name: &str, f: fn(&[String])| {
            self.interp.register(
                name,
                Box::new(move |a| {
                    f(a);
                    Ok(Value::Str(String::new()))
                }),
            );
        };
        reg("::informal::check_at", |a| {
            check::at(&a[1], a[2].parse().unwrap_or(0), a.get(3).map_or("", |s| s))
        });
        reg("::informal::check_fail", |a| check::tcl_error(&a[1]));
        reg("::informal::check_note", |a| {
            check::finding(check::Kind::Ignored, &a[1], &a[2])
        });
        self.interp.eval(check::DRIVER).expect("check driver");
        self.interp
            .set_var("informal_check_script", &script.to_string_lossy());
        let cmd = "::informal::check_run $::informal_check_script";
        if let Err(e) = self.interp.eval(cmd) {
            check::tcl_error(&e.message);
        }
        self.session.borrow_mut().dry_run = false;
        check::finish()
    }

    /// Evaluate an inline Tcl script string in the shell interpreter.
    pub fn eval(&self, script: &str) -> Result<String, TclError> {
        self.interp.eval(script)
    }

    /// Evaluate a Tcl script file from disk in the shell interpreter.
    pub fn source(&self, path: &Path) -> Result<String, TclError> {
        self.interp.eval_file(path)
    }
}

// ---------------------------------------------------------------- commands

const COMMON: &[(&str, Body)] = &[
    ("get_version", |_, _| {
        Ok(format!("informal {}", env!("CARGO_PKG_VERSION")).into())
    }),
    ("echo", |s, a| {
        if !s.dry_run {
            println!("{}", a[1..].join(" "));
        }
        Ok(().into())
    }),
    ("session", |s, _| {
        serde_json::to_string_pretty(s)
            .map(Value::from)
            .map_err(|e| e.to_string())
    }),
    ("set_lowering", design::set_lowering),
    ("check_assumptions", tasks::check_assumptions),
    ("set_vacuity", tasks::set_vacuity),
    ("set_engines", props::set_engines),
    ("set_prove_cache", tasks::set_prove_cache),
    ("set_prove_cache_path", tasks::set_prove_cache_path),
    ("set_prove_cache_mode", tasks::set_prove_cache_mode),
    ("check_conn", apps::check_conn),
    ("check_cov", apps::check_cov),
    ("check_xprop", apps::check_xprop),
    ("check_spv", apps::check_spv),
    ("check_sec", apps::check_sec),
    ("check_ag", apps::check_ag),
    ("check_csr", apps::check_csr),
    ("check_protocol", apps::check_protocol),
    ("why_cex", apps::why_cex),
    ("get_fv_complexity", apps::get_fv_complexity),
    ("blackbox_assistant", apps::blackbox_assistant),
    ("check_fv_setup", apps::check_fv_setup),
    ("report_fv_setup", apps::check_fv_setup),
    ("get_reset_info", apps::get_reset_info),
    ("abstract", apps::abstract_cmd),
    ("report_abstractions", apps::report_abstractions),
    ("set_abstractions", apps::set_abstractions),
    ("load_upf", lp::load_upf),
    ("read_liberty", lp::read_liberty),
    ("check_lp", lp::check_lp),
    ("report_lp", lp::report_lp),
    ("set_lp_waiver", lp::set_lp_waiver),
    ("compare_upf", lp::compare_upf),
    ("check_lpv", lp::check_lpv),
    ("read_sdc", sdc_overlay::read_sdc),
    ("load_sdc", sdc_overlay::read_sdc),
    ("set_sdc_mode", sdc_overlay::set_sdc_mode),
    ("report_sdc", sdc_overlay::report_sdc),
    ("load_overlay", sdc_overlay::load_overlay),
    ("report_overlay", sdc_overlay::report_overlay),
];

const JG: &[(&str, Body)] = &[
    ("clear", design::clear),
    ("analyze", design::jg_analyze),
    ("elaborate", design::jg_elaborate),
    ("clock_cmd", design::clock_cmd),
    ("reset", design::reset),
    ("assert", |s, a| props::jg_prop(s, a, Kind::Assert)),
    ("assume", |s, a| props::jg_prop(s, a, Kind::Assume)),
    ("cover", |s, a| props::jg_prop(s, a, Kind::Cover)),
    ("prove", prove_cmd::prove),
    ("get_property_list", props::get_property_list),
    ("get_status", props::get_status),
    ("set_prove_time_limit", prove_cmd::set_prove_time_limit),
    (
        "set_prove_per_property_time_limit",
        prove_cmd::set_prove_per_property_time_limit,
    ),
    (
        "set_prove_total_time_limit",
        prove_cmd::set_prove_total_time_limit,
    ),
    ("set_prove_effort", prove_cmd::set_prove_effort),
    (
        "set_prove_orchestration",
        prove_cmd::set_prove_orchestration,
    ),
    ("set_engine_mode", props::set_engine_mode),
    ("report", props::report),
    ("get_design_info", design::get_design_info),
    ("get_property_info", props::get_property_info),
    ("get_stats", props::get_stats),
    ("stopat", tasks::stopat),
    ("task", tasks::task),
    ("get_task_list", tasks::get_task_list),
    ("visualize", props::visualize),
    ("set_proofgrid_per_engine_max_jobs", |_, _| Ok(().into())),
    ("set_proofgrid_per_engine_max_local_jobs", |_, _| {
        Ok(().into())
    }),
    ("set_proofgrid_max_local_jobs", |_, _| Ok(().into())),
    ("set_proofgrid_max_jobs", |_, _| Ok(().into())),
    ("set_proofgrid_mode", |_, _| Ok(().into())),
    ("set_max_trace_length", prove_cmd::set_max_trace_length),
];

const VCF: &[(&str, Body)] = &[
    ("set_blackbox", design::set_blackbox),
    ("set_fml_appmode", design::set_fml_appmode),
    ("set_fml_var", prove_cmd::set_fml_var),
    ("read_file", design::vcf_read_file),
    ("analyze", design::vcf_analyze),
    ("elaborate", design::vcf_elaborate),
    ("create_clock", design::create_clock),
    ("snip_driver", tasks::stopat),
    ("create_reset", design::create_reset),
    ("sim_run", |_, _| Ok(().into())),
    ("sim_save_reset", |_, _| Ok(().into())),
    ("fvassert", |s, a| props::vcf_prop(s, a, Kind::Assert)),
    ("fvassume", |s, a| props::vcf_prop(s, a, Kind::Assume)),
    ("fvcover", |s, a| props::vcf_prop(s, a, Kind::Cover)),
    ("fvdisable", |s, a| props::set_enabled(s, &a[1..], false)),
    ("fvenable", |s, a| props::set_enabled(s, &a[1..], true)),
    ("check_fv", prove_cmd::check_fv),
    ("report_fv", props::report_fv),
    ("get_props", props::get_props),
];

/// Command names a flavor defines (its map plus the commands shared by
/// both), sorted: what the console completes a first word against.
pub fn command_names(flavor: Flavor) -> Vec<&'static str> {
    let own: &[(&str, Body)] = match flavor {
        Flavor::Jg => JG,
        Flavor::Vcf => VCF,
    };
    let mut names: Vec<&str> = COMMON.iter().chain(own).map(|c| c.0).collect();
    if flavor == Flavor::Jg {
        names.extend(["include", "clock"]);
    }
    names.retain(|n| !n.ends_with("_cmd"));
    names.sort_unstable();
    names.dedup();
    names
}

/// Console Tab completion: command names of `flavor`, then property names,
/// that start with `prefix` (each list sorted, no duplicates). An empty
/// prefix matches nothing, so Tab on an empty prompt does not dump the map.
pub fn complete(flavor: Flavor, props: &[String], prefix: &str) -> Vec<String> {
    if prefix.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = command_names(flavor)
        .into_iter()
        .filter(|n| n.starts_with(prefix))
        .map(String::from)
        .collect();
    let mut ps: Vec<&String> = props.iter().filter(|p| p.starts_with(prefix)).collect();
    ps.sort();
    ps.dedup();
    for p in ps {
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// Status words for use by callers that want the result of a whole script.
pub fn summary(s: &Session) -> Vec<(String, &'static str)> {
    s.props
        .iter()
        .filter(|p| p.kind != Kind::Assume)
        .map(|p| {
            (
                p.name.clone(),
                if matches!(p.status, Status::Unprocessed) {
                    "unprocessed"
                } else {
                    p.status.word()
                },
            )
        })
        .collect()
}
