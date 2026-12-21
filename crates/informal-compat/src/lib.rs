//! The vendor-style Tcl shell (`informal shell`): JasperGold and VC Formal
//! script commands over an FPV session and its formal apps.
//! `informal-fpv` re-exports it as `informal_fpv::compat`.
//!
//! # Architecture
//!
//! All Tcl commands are grouped under [`compat`], where flavor-independent
//! commands live in `::informal::*` (imported into both `::jg::*` and
//! `::vcf::*`), and flavor-specific commands live in their respective
//! namespaces. Check mode ([`compat::check`]) dry-runs scripts without
//! elaborating or proving, while [`compat::help`] provides the single-source
//! command catalog used by interactive `help` and `informal docgen`.

#![warn(missing_docs)]

pub mod compat;

use informal_app_conn::conn;
use informal_app_csr::csr;
use informal_app_protocol::protocol;
use informal_debug::why_cex;
#[cfg(test)]
use informal_session::progress;
use informal_session::{ag, cache, complexity, cov, lp, sec, session, spv, xprop};
