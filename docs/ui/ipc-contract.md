# Desktop Workbench Tauri IPC Contract

The InFormal desktop application (`ui/src-tauri/`) bridges the React/TypeScript frontend (`ui/src/backend.ts`) to a single `informal_fpv::Worker` shell thread, an optional Ask-mode LLM client, and a local Unix-socket MCP server (`informal mcp --connect`).

## Rust Module Layout (`ui/src-tauri/src/`)

| Module | Responsibility |
| --- | --- |
| `main.rs` | macOS launch `PATH` augmentation, CLI script arg parsing (skipping `-psn_*`), worker & AI socket startup, Tauri command registration |
| `state.rs` | Global caches (`DESIGN_FILES`, `PROP_NAMES`, `FLAVOR`, `LAST_SESSION`), mutex poison recovery, `EventSink`, `tcl_quote`, sandboxed path helpers (`vcd_in`, `text_in`, `find_on_path`) |
| `commands.rs` | Shell, trace, source, external tool, AI proposal, structured workbench tool, and pop-out window IPC commands |
| `templates.rs` | Materialization of built-in starter templates (`template:axi4lite`, `template:csr`) into `<active_workdir>/templates/` |
| `llm.rs` | Ask-mode provider configuration (`config/llm.toml`), health probes, streaming `ask`, and race-free `ask_cancel` |
| `ai.rs` | Local Unix-socket MCP server (`0o600`), `Window` action bridge for agent `gui_*` tools |
| `ask.rs` | Read-only Ask-mode tool allowlist (`TOOLS`), system prompt builder, and fenced Tcl extraction (`split_answer`) |

---

## Tauri Commands (`invoke`)

### Shell & Session Commands

| Command | Arguments | Return Type | Notes |
| --- | --- | --- | --- |
| `snapshot` | none | `Reply` | Non-blocking live snapshot when a prove is running; queued `Request::Snapshot` when idle |
| `shell_eval` | `script: string` | `Reply` | Evaluates Tcl on the shell worker thread and refreshes cached file/property lists |
| `shell_source` | `path: string` | `Reply` | Sources `.tcl`, wraps `.sv`/`.svh` with `tcl_quote`, or materializes `template:<name>` in `active_workdir()` |
| `shell_flavor` | `flavor: "jg" \| "vcf"` | `Reply` | Switches the active Tcl flavor |
| `current_flavor` | none | `"jg" \| "vcf"` | Reads cached flavor without blocking on the shell worker |
| `shell_complete` | `prefix: string` | `string[]` | Tab-completes flavor commands and cached property names even during an active prove |
| `shell_stop` | none | `Reply` | Sets the shared worker stop flag immediately without queueing |

### Source, Trace & External Tool Commands

| Command | Arguments | Return Type | Security Boundary |
| --- | --- | --- | --- |
| `read_text` | `path: string` | `string` | Restricted by `text_in` to canonical paths under current working directory or `DESIGN_FILES` |
| `read_trace` | `path: string` | `string` | Restricted by `vcd_in` to canonical `.vcd`/`.fst` files inside `active_workdir()` |
| `read_trace_bin` | `path: string` | raw `Uint8Array` (`IFTR` v1) | Restricted by `vcd_in`; prefers `.fst` sibling when present |
| `read_trace_meta` | `path: string` | `TraceMeta` | Restricted by `vcd_in`; reads FST/VCD header without value-change blocks |
| `read_trace_window` | `path, firstFrame, lastFrame, signals?` | raw `Uint8Array` (`IFTR` v1) | Restricted by `vcd_in`; random-access FST window streaming |
| `tool_available` | `name: string` | `boolean` | Plain executable names `[A-Za-z0-9_-]+` only (`find_on_path`) |
| `open_in_surfer` | `path: string` | `void` | Restricted by `vcd_in`; spawns `surfer` detached in its own process group |

### Ask Mode LLM Commands

| Command | Arguments | Return Type | Notes |
| --- | --- | --- | --- |
| `llm_status` | none | `LlmStatus` | Probes active provider health with an 8 s timeout |
| `llm_providers` | none | `ProviderEntry[]` | Lists providers configured in `config/llm.toml` |
| `llm_select` | `name: string` | `LlmStatus` | Switches active provider for this process (never writes `config/llm.toml`) |
| `ask` | `id: number, prompt: string, context?: string` | `number` | Streams answer via `ask-delta` / `ask-step` / `ask-done`; aborts any prior task with the same `id` |
| `ask_cancel` | `id: number` | `boolean` | Atomically removes and aborts task `id`, emitting at most one `"cancelled"` `ask-done` event |

### AI Interface, Workbench Tools & Window Commands

| Command | Arguments | Return Type | Notes |
| --- | --- | --- | --- |
| `ai_status` | none | `AiStatus` | Reports mode (`read-only`/`propose`/`auto`), Unix socket path, and proposals |
| `ai_decide` | `id: number, accept: boolean` | `AiProposal` | Applies or rejects a pending agent proposal |
| `ui_state` | `state: GuiState` | `void` | Updates cached window state read by external `gui_state` MCP calls |
| `ai_gui_done` | `id: number, state?: GuiState, error?: string` | `void` | Completes a pending `"ai-gui"` request from an external agent |
| `workbench_tool` | `tool: string, args: object` | `object` | Allowlisted workbench/diagnostic tools (including `formal_fix_apply` which writes RTL files) (`schematic_get`, `formal_lint`, `formal_fix_apply`, `signal_nav`, `fv_complexity`, `spec_audit`, `why_cex`, `cex_diagnose`, `convergence_diagnose`, `proposal_validate`, `open_workbench`) |
| `pop_out_window` | `kind: "trace" \| "schematic", title: string` | `void` | Opens or focuses a secondary monitor webview window (`index.html?popout=<kind>`) |

---

## Backend-to-Frontend Events (`listen`)

| Event Name | Payload Type | Producer |
| --- | --- | --- |
| `prove-progress` | `ProveProgress` | `state::EventSink::progress` during active proves |
| `console-line` | `{ text: string, kind: "out" \| "err" }` | `state::EventSink::line` |
| `engine-log` | `EngineLine` | `state::EventSink::engine_log` |
| `ask-delta` | `{ id: number, text: string }` | `llm::ask` token streaming |
| `ask-step` | `{ id: number, text: string }` | `llm::ask` read-only tool invocation trace |
| `ask-done` | `AskDone` | `llm::ask` or `llm::ask_cancel` (at-most-once per `id`) |
| `ai-activity` | `string` (tool name) | `ai::Api` change hook after external agent tool calls |
| `ai-gui` | `{ id: number, action: GuiAction }` | `ai::Window` forwarding external agent `gui_*` tool calls |
