//! Command documentation entries for flavor-independent SDC 2.1 multi-mode
//! constraint commands and DesignGraph overlay provenance commands (`read_sdc`
//! through `report_overlay`).
//!
//! Entries are ordered canonically and concatenated into
//! `help::COMMAND_DOCS` at compile time.

use super::{opt, Category, CmdDoc, DocFlavor};

pub(super) const DOCS: &[CmdDoc] = &[
    CmdDoc {
        name: "read_sdc",
        flavor: DocFlavor::Common,
        category: Category::DesignSetup,
        summary: "Load an SDC 2.1 timing/clock constraint file into a named mode overlay",
        usage: "read_sdc [-mode <func|scan|mbist|...>] [-apply] <file.sdc>",
        options: &[
            opt("-mode <name>", "Target timing/constraint mode (default `func`)"),
            opt("-apply", "Immediately apply clock period ratios and case-analysis constraints to the session"),
        ],
        ignored_options: &[],
        equivalent: Some("Alias: `load_sdc`"),
        example: "read_sdc -mode func -apply chip_func.sdc",
        notes: "Supports create_clock, create_generated_clock, set_clock_groups, set_input_delay, set_output_delay, set_false_path, set_multicycle_path, and set_case_analysis.",
    },
    CmdDoc {
        name: "load_sdc",
        flavor: DocFlavor::Common,
        category: Category::DesignSetup,
        summary: "Load an SDC 2.1 timing/clock constraint file (alias for `read_sdc`)",
        usage: "load_sdc [-mode <func|scan|mbist|...>] [-apply] <file.sdc>",
        options: &[
            opt("-mode <name>", "Target timing/constraint mode (default `func`)"),
            opt("-apply", "Immediately apply clock period ratios and case-analysis constraints to the session"),
        ],
        ignored_options: &[],
        equivalent: Some("Alias: `read_sdc`"),
        example: "load_sdc -mode scan chip_scan.sdc",
        notes: "",
    },
    CmdDoc {
        name: "set_sdc_mode",
        flavor: DocFlavor::Common,
        category: Category::DesignSetup,
        summary: "Switch active SDC mode overlay (`func`, `scan`, `mbist`, ...) and apply its clocks/constraints",
        usage: "set_sdc_mode [<mode>] [-apply|-no_apply]",
        options: &[
            opt("-apply", "Apply mode clocks and set_case_analysis assumptions to the session (default)"),
            opt("-no_apply", "Switch active mode metadata without altering session clocks or assumptions"),
        ],
        ignored_options: &[],
        equivalent: None,
        example: "set_sdc_mode scan -apply",
        notes: "With no arguments, returns the current active SDC mode name.",
    },
    CmdDoc {
        name: "report_sdc",
        flavor: DocFlavor::Common,
        category: Category::DesignSetup,
        summary: "Report loaded SDC 2.1 constraints and multi-mode overlays",
        usage: "report_sdc [-mode <name>] [-json]",
        options: &[
            opt("-mode <name>", "Inspect one specific SDC mode instead of the active mode"),
            opt("-json", "Emit structured JSON instead of a one-line summary"),
        ],
        ignored_options: &[],
        equivalent: None,
        example: "report_sdc -json",
        notes: "",
    },
    CmdDoc {
        name: "load_overlay",
        flavor: DocFlavor::Common,
        category: Category::FormalApps,
        summary: "Ingest a DesignGraph (`design_graph/1`) multi-domain JSON overlay with SHA-256 provenance",
        usage: "load_overlay <design_graph.json>",
        options: &[],
        ignored_options: &[],
        equivalent: None,
        example: "load_overlay design_graph.json",
        notes: "Unifies RTL, CSR/RDL/IP-XACT, UPF, and multi-mode SDC artifacts and returns the merged DesignGraph JSON.",
    },
    CmdDoc {
        name: "report_overlay",
        flavor: DocFlavor::Common,
        category: Category::FormalApps,
        summary: "Export the live unified DesignGraph (`design_graph/1`) overlay and provenance graph",
        usage: "report_overlay [-json]",
        options: &[
            opt("-json", "Emit the full `design_graph/1` JSON document including provenance digests and cross-links"),
        ],
        ignored_options: &[],
        equivalent: None,
        example: "report_overlay -json",
        notes: "",
    },
];
