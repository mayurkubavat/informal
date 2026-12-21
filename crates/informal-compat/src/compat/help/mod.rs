//! Authoritative Tcl command metadata and interactive `help` command for
//! `informal shell`.
//!
//! This catalog is the single source of truth for:
//! 1. Interactive `help [cmd|-all|-jg|-vcf|-apps|-json]` inside `informal shell`.
//! 2. Auto-generated Markdown reference manuals (`informal docgen`:
//!    `docs/reference/tcl-commands.md` and `docs/reference/jg-vcf-crosswalk.md`).
//!
//! Command entries are partitioned by functional group across private sibling
//! modules (`common_docs`, `debug_lp_docs`, `jg_docs`, `vcf_docs`, `sdc_docs`)
//! and concatenated at compile time into [`COMMAND_DOCS`] in their canonical
//! order. A unit test in `compat::tests` enforces 1:1 coverage against
//! `COMMON`, `JG`, and `VCF` so a new Tcl command cannot ship without
//! documentation.

mod common_docs;
mod debug_lp_docs;
mod jg_docs;
mod sdc_docs;
mod vcf_docs;

use super::{glob, Flavor};
use serde::Serialize;

/// Tcl command namespace / shell flavor to which a [`CmdDoc`] entry belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DocFlavor {
    /// Available in all flavors (`::informal::*`, imported into both `jg` and `vcf`).
    Common,
    /// JasperGold-flavor command (`::jg::*`).
    Jg,
    /// VC Formal-flavor command (`::vcf::*`).
    Vcf,
}

impl DocFlavor {
    /// Short lowercase identifier used in help headers, tags, and JSON output.
    pub fn label(self) -> &'static str {
        match self {
            DocFlavor::Common => "common",
            DocFlavor::Jg => "jg",
            DocFlavor::Vcf => "vcf",
        }
    }
}

/// Functional category used to group commands in `help` summaries and manuals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Design ingestion, elaboration, clocks, resets, black-boxing, and SDC modes.
    DesignSetup,
    /// Assertions, assumptions, covers, cut points (`stopat`), and formal tasks.
    PropertiesAndTasks,
    /// Proof execution, engine configuration, time limits, and verdict reporting.
    ProvingAndEngines,
    /// Root-cause debug (`why_cex`), COI complexity, setup audits, and abstractions.
    DebugAndComplexity,
    /// Turnkey formal applications (`check_conn`, `check_cov`, `check_lp`, etc.).
    FormalApps,
    /// Lowering switches, assumption vacuity checks, and content-addressed proof cache.
    EnvironmentAndCache,
    /// General shell helpers (`help`, `get_version`, `echo`, `session`, `include`).
    Utilities,
}

impl Category {
    /// All categories in canonical display order for `help` and reference docs.
    pub const ALL: &'static [Category] = &[
        Category::DesignSetup,
        Category::PropertiesAndTasks,
        Category::ProvingAndEngines,
        Category::DebugAndComplexity,
        Category::FormalApps,
        Category::EnvironmentAndCache,
        Category::Utilities,
    ];

    /// Human-readable section heading for this category.
    pub fn title(self) -> &'static str {
        match self {
            Category::DesignSetup => "Design Setup (Analyze, Elaborate, Clocks, Reset, Blackbox)",
            Category::PropertiesAndTasks => "Properties, Cut Points, and Tasks",
            Category::ProvingAndEngines => "Proving, Engines, and Reporting",
            Category::DebugAndComplexity => "Debugging, Complexity, and Abstraction",
            Category::FormalApps => "Formal Apps",
            Category::EnvironmentAndCache => "Environment, Vacuity, Lowering, and Proof Cache",
            Category::Utilities => "Shell Utilities",
        }
    }
}

/// Documentation entry for a single supported command-line option or flag.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct OptDoc {
    /// Option flag syntax (for example `"-task <T>"` or `"-json"`).
    pub flag: &'static str,
    /// Concise description of the option's effect.
    pub desc: &'static str,
}

/// Complete documentation record for one Tcl shell command.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CmdDoc {
    /// Unqualified Tcl command name (for example `"prove"` or `"check_fv"`).
    pub name: &'static str,
    /// Shell flavor namespace in which this command is defined.
    pub flavor: DocFlavor,
    /// Functional category under which this command is grouped.
    pub category: Category,
    /// One-line summary of what the command does.
    pub summary: &'static str,
    /// Synopsis line showing positional arguments and options.
    pub usage: &'static str,
    /// Supported options honoured by InFormal.
    pub options: &'static [OptDoc],
    /// Vendor engine/GUI options accepted and ignored with a diagnostic note.
    pub ignored_options: &'static [&'static str],
    /// Cross-flavor or CLI equivalent command, if any.
    pub equivalent: Option<&'static str>,
    /// Short copy-pasteable Tcl usage example(s).
    pub example: &'static str,
    /// Additional behavioral caveats or implementation notes.
    pub notes: &'static str,
}

pub(super) const fn opt(flag: &'static str, desc: &'static str) -> OptDoc {
    OptDoc { flag, desc }
}

const TOTAL_DOCS: usize = common_docs::DOCS.len()
    + debug_lp_docs::DOCS.len()
    + jg_docs::DOCS.len()
    + vcf_docs::DOCS.len()
    + sdc_docs::DOCS.len();

const COMMAND_DOCS_ARRAY: [CmdDoc; TOTAL_DOCS] = {
    let mut arr = [common_docs::DOCS[0]; TOTAL_DOCS];
    let slices: [&[CmdDoc]; 5] = [
        common_docs::DOCS,
        debug_lp_docs::DOCS,
        jg_docs::DOCS,
        vcf_docs::DOCS,
        sdc_docs::DOCS,
    ];
    let mut idx = 0;
    let mut s = 0;
    while s < slices.len() {
        let slice = slices[s];
        let mut i = 0;
        while i < slice.len() {
            arr[idx] = slice[i];
            idx += 1;
            i += 1;
        }
        s += 1;
    }
    arr
};

/// Authoritative catalog of all documented Tcl shell commands across `common`,
/// `jg`, and `vcf` flavors.
pub const COMMAND_DOCS: &[CmdDoc] = &COMMAND_DOCS_ARRAY;

/// Return the complete slice of documented Tcl shell commands.
pub fn all_docs() -> &'static [CmdDoc] {
    COMMAND_DOCS
}

/// Serialize [`COMMAND_DOCS`] into a [`serde_json::Value`] array.
pub fn to_json() -> serde_json::Value {
    serde_json::to_value(COMMAND_DOCS).expect("CmdDoc serializes cleanly")
}

/// Format a categorized command list for interactive `help`.
pub fn format_summary(flavor: Option<DocFlavor>, apps_only: bool, pattern: Option<&str>) -> String {
    let mut out = String::new();
    let header = match (flavor, apps_only, pattern) {
        (_, true, _) => "InFormal Formal Apps (available in all flavors):".to_string(),
        (Some(DocFlavor::Jg), false, None) => {
            "InFormal Tcl Commands (active flavor: jg + common):".to_string()
        }
        (Some(DocFlavor::Vcf), false, None) => {
            "InFormal Tcl Commands (active flavor: vcf + common):".to_string()
        }
        (None, false, None) => "InFormal Tcl Commands (all flavors: common, jg, vcf):".to_string(),
        (_, false, Some(p)) => format!("InFormal Tcl Commands matching `{p}`:"),
        (Some(DocFlavor::Common), false, None) => "InFormal Common Commands:".to_string(),
    };
    out.push_str(&header);
    out.push('\n');

    let mut matched = 0usize;
    for &cat in Category::ALL {
        if apps_only && cat != Category::FormalApps {
            continue;
        }
        let items: Vec<&CmdDoc> = COMMAND_DOCS
            .iter()
            .filter(|d| d.category == cat)
            .filter(|d| match flavor {
                None => true,
                Some(DocFlavor::Common) => d.flavor == DocFlavor::Common,
                Some(f) => d.flavor == f || d.flavor == DocFlavor::Common,
            })
            .filter(|d| match pattern {
                None => true,
                Some(p) => {
                    let pat = if p.contains('*') || p.contains('?') {
                        p.to_string()
                    } else {
                        format!("*{p}*")
                    };
                    glob(&pat, d.name)
                        || d.summary
                            .to_ascii_lowercase()
                            .contains(&p.to_ascii_lowercase())
                }
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        out.push_str(&format!("\n{}\n", cat.title()));
        for d in items {
            matched += 1;
            let tag = match d.flavor {
                DocFlavor::Common => "",
                DocFlavor::Jg if flavor.is_none() => " [jg]",
                DocFlavor::Vcf if flavor.is_none() => " [vcf]",
                _ => "",
            };
            out.push_str(&format!("  {:<38} {}{}\n", d.name, d.summary, tag));
        }
    }
    if matched == 0 {
        out.push_str("  (no matching commands)\n");
    } else {
        out.push_str("\nTip: run `help <command>` for options and examples, or `help -all` / `help -apps`.\n");
    }
    out
}

/// Format detailed documentation for a single command (supporting `jg::cmd` / `vcf::cmd`).
pub fn format_command(raw_name: &str, preferred: Flavor) -> Result<String, String> {
    let (explicit_flavor, name) = if let Some(rest) = raw_name.strip_prefix("jg::") {
        (Some(DocFlavor::Jg), rest)
    } else if let Some(rest) = raw_name.strip_prefix("vcf::") {
        (Some(DocFlavor::Vcf), rest)
    } else if let Some(rest) = raw_name.strip_prefix("informal::") {
        (Some(DocFlavor::Common), rest)
    } else {
        (None, raw_name)
    };
    let name = name.strip_prefix("::").unwrap_or(name);
    let pref = match preferred {
        Flavor::Jg => DocFlavor::Jg,
        Flavor::Vcf => DocFlavor::Vcf,
    };

    let matches: Vec<&CmdDoc> = COMMAND_DOCS
        .iter()
        .filter(|d| d.name == name)
        .filter(|d| match explicit_flavor {
            Some(f) => d.flavor == f || (f != DocFlavor::Common && d.flavor == DocFlavor::Common),
            None => true,
        })
        .collect();

    if matches.is_empty() {
        let near: Vec<&str> = COMMAND_DOCS
            .iter()
            .filter(|d| d.name.contains(name) || name.contains(d.name))
            .map(|d| d.name)
            .collect();
        let hint = if near.is_empty() {
            "Run `help -all` to list all commands.".to_string()
        } else {
            format!("Similar commands: {}", near.join(", "))
        };
        return Err(format!("help: unknown command `{raw_name}`. {hint}"));
    }

    let doc = matches
        .iter()
        .copied()
        .find(|d| d.flavor == pref)
        .or_else(|| {
            matches
                .iter()
                .copied()
                .find(|d| d.flavor == DocFlavor::Common)
        })
        .unwrap_or(matches[0]);

    let mut out = String::new();
    out.push_str(&format!(
        "{} [{}] — {}\n",
        doc.name,
        doc.flavor.label(),
        doc.summary
    ));
    out.push_str(&format!("Category: {}\n", doc.category.title()));
    out.push_str(&format!("\nUsage:\n  {}\n", doc.usage));
    if !doc.options.is_empty() {
        out.push_str("\nOptions:\n");
        for o in doc.options {
            out.push_str(&format!("  {:<30} {}\n", o.flag, o.desc));
        }
    }
    if !doc.ignored_options.is_empty() {
        out.push_str(&format!(
            "\nAccepted & ignored vendor options:\n  {}\n",
            doc.ignored_options.join(", ")
        ));
    }
    if let Some(eq) = doc.equivalent {
        out.push_str(&format!("\nCross-flavor equivalent:\n  {eq}\n"));
    }
    if !doc.notes.is_empty() {
        out.push_str(&format!("\nNotes:\n  {}\n", doc.notes));
    }
    if !doc.example.is_empty() {
        out.push_str(&format!(
            "\nExample:\n  {}\n",
            doc.example.replace('\n', "\n  ")
        ));
    }
    if explicit_flavor.is_none() && matches.len() > 1 {
        let others: Vec<String> = matches
            .iter()
            .filter(|d| d.flavor != doc.flavor)
            .map(|d| format!("{}::{}", d.flavor.label(), d.name))
            .collect();
        out.push_str(&format!(
            "\nAlso defined in another flavor: {} (run `help {}` to inspect).\n",
            others.join(", "),
            others[0]
        ));
    }
    Ok(out)
}

/// Evaluate the `help` Tcl command.
pub fn eval_help(args: &[String], active: Flavor) -> Result<String, String> {
    let active_doc = match active {
        Flavor::Jg => DocFlavor::Jg,
        Flavor::Vcf => DocFlavor::Vcf,
    };
    let mut filter: Option<Option<DocFlavor>> = None;
    let mut apps_only = false;
    let mut json_mode = false;
    let mut pos: Vec<&str> = Vec::new();
    let mut after_sep = false;

    for w in &args[1..] {
        if after_sep {
            pos.push(w.as_str());
            continue;
        }
        match w.as_str() {
            "--" => after_sep = true,
            "-all" => filter = Some(None),
            "-jg" => filter = Some(Some(DocFlavor::Jg)),
            "-vcf" => filter = Some(Some(DocFlavor::Vcf)),
            "-common" => filter = Some(Some(DocFlavor::Common)),
            "-apps" => apps_only = true,
            "-json" => json_mode = true,
            "-verbose" => {}
            other if other.starts_with('-') => {
                return Err(format!(
                    "help: unsupported option `{other}` (use -all, -jg, -vcf, -common, -apps, -verbose, -json)"
                ));
            }
            other => pos.push(other),
        }
    }

    if json_mode {
        return serde_json::to_string_pretty(&to_json()).map_err(|e| e.to_string());
    }

    if let [single] = pos.as_slice() {
        if !single.contains('*') && !single.contains('?') && filter.is_none() && !apps_only {
            return format_command(single, active);
        }
        return Ok(format_summary(
            filter.unwrap_or(Some(active_doc)),
            apps_only,
            Some(single),
        ));
    }

    if !pos.is_empty() {
        return Err("help: expected at most one command name or pattern".into());
    }

    Ok(format_summary(
        filter.unwrap_or(Some(active_doc)),
        apps_only,
        None,
    ))
}
