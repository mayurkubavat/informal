//! Automated CSR / Register-Block Formal Verification App (`check_csr`).
//!
//! Ingests **OpenTitan HJSON/JSON**, **CSV**, **SystemRDL 2.0 (`.rdl`)**,
//! **IEEE 1685 IP-XACT XML (`.xml`)**, or **UVM RAL SystemVerilog
//! (`uvm_reg_block` / `uvm_reg`)** register specifications, resolves each
//! register/field against the elaborated RTL netlist, and populates task `CSR`
//! (or `-task <name>`) with formal SVA assertions verifying:
//! 1. Post-reset values (`csr_<reg>_<field>_reset`)
//! 2. Read-back multiplexing & `WO` read-zero masking (`csr_<reg>_<field>_read`)
//! 3. Software access policies: `RW`, `RO`, `W1C`/`RW1C`, `W1S`/`RW1S`,
//!    `W0C`/`RW0C`, `WO`, `RC` (`csr_<reg>_<field>_access`)
//! 4. Write-enable lock protection (`regwen`, `csr_<reg>_<field>_lock`)
//! 5. Address decode non-aliasing (`csr_<reg>_<field>_no_alias`)

mod parsers;
mod synth;

use serde::Serialize;

pub use crate::ipxact::parse_ipxact_csr;
pub use crate::rdl::parse_rdl_csr;
pub use parsers::{normalize_hjson_to_json, parse_csv_csr, parse_hjson_csr, parse_sv_ral_csr};
pub use synth::{format_csr_report, load_csr_into_session};

/// Default formal verification task name populated by `check_csr`.
pub const DEFAULT_CSR_TASK: &str = "CSR";

/// Canonical specification of a single bit-field within a CSR register.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CsrFieldSpec {
    /// Field name within its parent register.
    pub name: String,
    /// Least-significant bit index of the field inside the register.
    pub lsb: u32,
    /// Field width in bits.
    pub width: u32,
    /// Normalized software access policy (e.g., `RW`, `RO`, `WO`, `RW1C`, `RW1S`, `RW0C`, `RC`).
    pub access: String,
    /// Expected post-reset value of the field (masked to [`Self::width`] bits).
    pub reset: u64,
    /// Whether the specification explicitly defines a reset value for this field.
    pub has_reset: bool,
    /// Whether hardware may modify this field asynchronously to software writes.
    pub volatile: bool,
    /// Optional explicit RTL signal path overriding automatic signal resolution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtl_path: Option<String>,
}

/// Canonical specification of a single CSR register and its constituent fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CsrRegSpec {
    /// Register name.
    pub name: String,
    /// Byte address offset relative to the register block base.
    pub offset: u64,
    /// Total register width in bits (typically `32` or `64`).
    pub reg_width: u32,
    /// Optional write-enable lock register or signal name (`regwen`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regwen: Option<String>,
    /// Bit-fields belonging to this register.
    pub fields: Vec<CsrFieldSpec>,
}

/// Bus-interface signal bindings and timing options for CSR property synthesis.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CsrBusConfig {
    /// Optional explicit RTL address bus signal name; auto-detected when `None`.
    pub addr: Option<String>,
    /// Optional explicit RTL write-data bus signal name; auto-detected when `None`.
    pub wdata: Option<String>,
    /// Optional explicit RTL read-data bus signal name; auto-detected when `None`.
    pub rdata: Option<String>,
    /// Optional explicit RTL write-enable expression; auto-detected when `None`.
    pub we: Option<String>,
    /// Optional explicit RTL read-enable expression; auto-detected when `None`.
    pub re: Option<String>,
    /// Optional signal-name prefix prepended when resolving register/field flops in RTL.
    pub prefix: String,
    /// Read-data latency in clock cycles (`0` for combinational read-back, `>= 1` for registered).
    pub read_latency: u32,
}
