//! `informal`: command-line entry point.
//!
//! ```text
//! informal info   <model.btor2>                       parse, validate, print features
//! informal fmt    <model.btor2>                       print canonical Btor2
//! informal check  <model> [--engines F] [--timeout S] run the portfolio
//!                 [--certificate DIR]                 and write a checkable certificate
//! informal simp   <model>                             bit-level model before / after preprocessing
//! informal lower  <files.sv> [--top T] [-D X]         SystemVerilog to Btor2 (svlang)
//! informal shell  [script.tcl] [--flavor jg|vcf]      JasperGold / VC Formal style Tcl
//!                 [--certificate DIR]                 and a certificate per property
//! informal mcp    [--mode M] [--root DIR]             serve one FPV session to an AI model
//! informal reduce <model.aig> (--disagree A,B | --test CMD) [-o small.aag]
//! informal split  <model.aig> [--timeout S] [--jobs N] prove a wide property term by term
//! informal bench  <dir> [--engines F] [--timeout S] [--each] [--jobs N] [--db runs.jsonl]
//! ```

#![warn(missing_docs)]

mod bench;
mod bundle;
mod cli;
mod docgen;
mod engines;
mod reduce;
mod repl;
mod report;
mod shell_mcp;
mod split;
mod verify;

use clap::{CommandFactory, Parser};
use cli::{Cli, Cmd};
use std::time::Duration;

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let budget = match cli.mem_gb {
        Some(gb) => cli::mem_gb_to_bytes(gb)?,
        None => informal_engine::memory::default_budget(
            informal_engine::memory::cgroup().map(|c| c.max),
            informal_engine::memory::total_bytes(),
        ),
    };
    informal_engine::memory::set_budget(budget);
    let isolate = cli.isolate || std::env::var_os("INFORMAL_ISOLATE").is_some();
    match cli.cmd {
        Cmd::Engine {
            name,
            model,
            timeout_ms,
            effort,
            max_depth,
        } => verify::run_engine(verify::EngineOpts {
            name,
            model,
            timeout_ms,
            effort,
            max_depth,
        })?,
        Cmd::Info { model } => verify::run_info(&model)?,
        Cmd::Fmt { model } => verify::run_fmt(&model)?,
        Cmd::Check {
            model,
            engines,
            timeout,
            only,
            json,
            certificate,
        } => verify::run_check(verify::CheckOpts {
            model,
            engines,
            timeout,
            only,
            json,
            certificate,
            isolate,
        })?,
        Cmd::Split {
            model,
            timeout,
            jobs,
            max_terms,
            slice,
            workdir,
            write_only,
        } => verify::run_split(split::Options {
            model,
            timeout: Duration::from_secs(timeout),
            jobs,
            max_terms,
            slice: Duration::from_secs(slice.max(1)),
            workdir,
            write_only,
        })?,
        Cmd::Simp {
            model,
            aag,
            aig,
            raw,
            no_simp,
        } => verify::run_simp(verify::SimpOpts {
            model,
            aag,
            aig,
            raw,
            no_simp,
        })?,
        Cmd::Reduce {
            model,
            disagree,
            test,
            engines,
            timeout,
            out,
            workdir,
        } => reduce::run_reduce(reduce::ReduceOpts {
            model,
            disagree,
            test,
            engines,
            timeout,
            out,
            workdir,
        })?,
        Cmd::Lower {
            files,
            top,
            define,
            skip_initial_checks,
            isunknown_is_false,
            strict_case_eq,
            x_zero,
            emit_svmeta,
        } => verify::run_lower(verify::LowerOpts {
            files,
            top,
            define,
            skip_initial_checks,
            isunknown_is_false,
            strict_case_eq,
            x_zero,
            emit_svmeta,
        })?,
        Cmd::Shell {
            script,
            flavor,
            engines,
            workdir,
            commands,
            check,
            json,
            report_json,
            junit,
            fail_on_cex,
            certificate,
        } => shell_mcp::run_shell(shell_mcp::ShellOpts {
            script,
            flavor,
            engines,
            workdir,
            commands,
            check,
            json,
            report_json,
            junit,
            fail_on_cex,
            certificate,
            isolate,
        })?,
        Cmd::Mcp {
            mode,
            root,
            engines,
            workdir,
            max_time,
            connect,
        } => shell_mcp::run_mcp(shell_mcp::McpOpts {
            mode,
            root,
            engines,
            workdir,
            max_time,
            connect,
            isolate,
        })?,
        Cmd::Bench {
            dir,
            engines,
            timeout,
            each,
            db,
            only,
            jobs,
        } => bench::run_bench(bench::BenchOpts {
            dir,
            engines,
            timeout,
            each,
            db,
            only,
            jobs,
            isolate,
        })?,
        Cmd::EqFilter {
            golden,
            top,
            clock,
            reset,
            lec,
            x_mode,
            timeout,
            engines,
            workdir,
            json,
            mutants,
        } => {
            let loaded = engines::load_engines(engines.as_deref(), &[], isolate)?;
            report::run_eq_filter(
                &golden,
                &mutants,
                &top,
                &clock,
                reset.as_deref(),
                lec,
                &x_mode,
                timeout,
                &workdir,
                loaded,
                json,
            )?;
        }
        Cmd::Docgen {
            out,
            llms_out,
            check,
        } => {
            let llms = if llms_out.as_os_str().is_empty() {
                None
            } else {
                Some(llms_out.as_path())
            };
            docgen::run(Cli::command(), &out, llms, check)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docgen_writes_and_checks_cleanly() {
        let dir = std::env::temp_dir().join(format!("informal-docgen-{}", std::process::id()));
        let ref_dir = dir.join("reference");
        let llms = dir.join("llms.txt");
        let _ = std::fs::remove_dir_all(&dir);
        docgen::run(Cli::command(), &ref_dir, Some(&llms), false).unwrap();
        docgen::run(Cli::command(), &ref_dir, Some(&llms), true).unwrap();
        let cli_md = std::fs::read_to_string(ref_dir.join("cli.md")).unwrap();
        assert!(cli_md.contains("### `informal shell`"));
        assert!(cli_md.contains("### `informal docgen`"));
        let tcl_md = std::fs::read_to_string(ref_dir.join("tcl-commands.md")).unwrap();
        assert!(tcl_md.contains("### `help` (`common`)"));
        assert!(tcl_md.contains("### `check_protocol` (`common`)"));
        let mcp_md = std::fs::read_to_string(ref_dir.join("mcp-tools.md")).unwrap();
        assert!(mcp_md.contains("### `spec_audit`"));
        assert!(mcp_md.contains("### `gui_present_cex`"));
        let idx: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(ref_dir.join("index.json")).unwrap())
                .unwrap();
        assert_eq!(idx["schema"], "informal.docs_index/1");
        assert!(llms.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
