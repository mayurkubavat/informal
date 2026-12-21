// Pure view-model helpers shared by the workbench components: status words,
// table cell text, sort keys, and light source scanning. No React here.

import type { DesignScope, EngineRun, PropStatus, Property, ProveProgress, StatusWord } from "./backend";
import { memText } from "./utils";
export { memText };

/** View-layer property status: backend status words plus `"running"` during active proves. */
export type ViewStatus = StatusWord | "running";

/** Property row in the UI, overlaying live progress and optional provisional state. */
export type ViewProp = Omit<Property, "status"> & {
  status: Omit<PropStatus, "status"> & { status: ViewStatus };
  provisional?: boolean;
};

/** One line in the interactive Tcl/Ask console transcript. */
export type LogLine = { kind: "in" | "out" | "err" | "ask-in" | "ask" | "ask-step"; text: string };
/** Structured command event displayed in the Messages dock tab. */
export type LogEvent = { at: Date; cmd: string; ok: boolean; ms: number; summary: string };
/** Workbench color theme preference. */
export type Theme = "system" | "light" | "dark";
/** Active center document tab kind. */
export type Center = "table" | "source" | "trace" | "schematic";
/** Active bottom dock tab kind. */
export type BottomTab = "console" | "details" | "messages" | "log" | "profiler" | "proposals" | "info" | "apps";
/** Active left sidebar tab kind. */
export type LeftTab = "tasks" | "design";
/** Sortable column identifier for the property table. */
export type SortKey = "kind" | "name" | "status" | "engine" | "bound" | "time" | "cpu" | "memory" | "lemmas" | "evidence" | "task";
/** Active status filter chip in the property table. */
export type StatusFilter = ViewStatus | "assume" | null;

/** Human-readable display label for each property view status. */
export const STATUS_LABEL: Record<ViewStatus, string> = {
  running: "Running",
  unprocessed: "Unprocessed",
  proven: "Proven",
  bounded_proven: "Bounded",
  cex: "CEX",
  covered: "Covered",
  unreachable: "Unreachable",
  undetermined: "Undetermined",
  error: "Error",
};
/** Ordered backend status words shown in the summary strip. */
export const SUMMARY: StatusWord[] = ["proven", "bounded_proven", "cex", "covered", "unreachable", "undetermined", "error"];
/** Severity-first sort order for property statuses. */
export const STATUS_ORDER: ViewStatus[] = ["error", "cex", "running", "undetermined", "covered", "unreachable", "bounded_proven", "proven", "unprocessed"];
/** Single-letter badge for property kinds (`A`, `C`, `M`). */
export const KIND_LETTER = { assert: "A", cover: "C", assume: "M" } as const;
/** Implicit task name used for properties not assigned to a named task. */
export const TASK = "<embedded>";
/** Return a property's task name, defaulting to [`TASK`]. */
export const taskOf = (p: { task?: string }) => p.task ?? TASK;

/** Optional property-table column keys that users can toggle via View > Columns. */
export type ColKey = "engine" | "bound" | "time" | "cpu" | "memory" | "lemmas" | "evidence" | "task";
/** Metadata for optional property-table columns. */
export const OPTIONAL_COLS: { key: ColKey; label: string; num?: boolean; title: string }[] = [
  { key: "engine", label: "Engine", title: "The engine whose verdict was taken (while running: the engine reporting the deepest bound)" },
  { key: "bound", label: "Bound", num: true, title: "CEX or cover: trace depth. Proven: ∞. Running: the bound reached so far" },
  { key: "time", label: "Time", num: true, title: "Wall time of the property's portfolio run (while running: elapsed)" },
  { key: "cpu", label: "CPU", num: true, title: "CPU time of the process and its engine processes while the property ran; can exceed the wall time" },
  { key: "memory", label: "Peak mem", num: true, title: "Peak resident memory, when it rose during this property's run" },
  { key: "lemmas", label: "Lemmas", num: true, title: "Clauses of the inductive invariant the winning engine gave" },
  { key: "evidence", label: "Proof", title: "What the winner gave: invariant, k-induction (with k), trace" },
  { key: "task", label: "Task", title: "The task the property belongs to" },
];
/** Optional columns hidden by default on initial layout. */
export const DEFAULT_HIDDEN: ColKey[] = ["cpu", "memory", "lemmas", "evidence"];

/** Format the display text for one optional property-table column cell. */
export function cell(p: ViewProp, k: ColKey): string {
  const st = p.status.status === "running" ? null : p.stats;
  switch (k) {
    case "engine": return p.status.engine ?? "";
    case "bound": return bound(p);
    case "time": return time(p);
    case "cpu": return st?.cpu_ms != null ? `${(st.cpu_ms / 1000).toFixed(2)}s` : "";
    case "memory": return st?.peak_rss_kb != null ? memText(st.peak_rss_kb) : "";
    case "lemmas": return st?.invariant_clauses != null ? String(st.invariant_clauses) : "";
    case "evidence":
      if (!st?.evidence) return "";
      return st.depth_kind === "k" && st.depth != null ? `${st.evidence} k=${st.depth}` : st.evidence;
    case "task": return taskOf(p);
  }
}

/** Format the Bound column cell (`∞`, depth, `k=...`, or error summary). */
export function bound(p: ViewProp): string {
  const s = p.status;
  switch (s.status) {
    case "running":
      return `k=${s.depth ?? 0}`;
    case "cex":
    case "covered":
      return String(s.depth ?? "?");
    case "proven":
    case "unreachable":
      return "∞";
    case "bounded_proven":
      return s.bound != null ? `k≤${s.bound}` : s.depth != null ? `k≤${s.depth}` : "bounded";
    case "undetermined":
      return s.reason ?? "";
    case "error":
      return (s.message ?? "").split("\n")[0];
    default:
      return "";
  }
}
/** Format an elapsed duration in milliseconds as `m:ss`. */
export function clock(ms: number): string {
  const t = Math.floor(Math.max(0, ms) / 1000);
  return `${Math.floor(t / 60)}:${String(t % 60).padStart(2, "0")}`;
}
/** Format the Time column cell for a running or completed property. */
export function time(p: ViewProp): string {
  if (p.status.status === "running") return clock(p.status.ms ?? 0);
  return p.status.ms !== undefined ? `${(p.status.ms / 1000).toFixed(2)}s` : "";
}
/** Return the effective status bucket key used for filtering and styling. */
export function statusKey(p: ViewProp): string {
  if (p.kind === "assume") return "assume";
  return p.enabled ? p.status.status : "unprocessed";
}
/** Return true if a property matches a case-insensitive text search query. */
export function matches(p: ViewProp, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  return [p.name, p.expr, p.status.engine ?? ""].some((s) => s.toLowerCase().includes(q));
}

/** Return the task-tree status group for a property (`"assume"` or raw status). */
export function groupOf(p: ViewProp): ViewStatus | "assume" {
  return p.kind === "assume" ? "assume" : p.status.status;
}
/** Format the human-readable status label for a property row. */
export function statusText(p: ViewProp): string {
  if (p.kind === "assume") return "Assumed";
  return p.enabled ? STATUS_LABEL[p.status.status] : "Disabled";
}

/** Extract the comparable sort key for a property along column `k`. */
export function sortValue(p: ViewProp, k: SortKey): string | number {
  switch (k) {
    case "kind": return p.kind;
    case "name": return p.name;
    case "status": return p.kind === "assume" ? 99 : STATUS_ORDER.indexOf(p.status.status);
    case "engine": return p.status.engine ?? "";
    case "bound": return p.status.bound ?? p.status.depth ?? (p.status.status === "proven" || p.status.status === "unreachable" ? 1e9 : -1);
    case "time": return p.status.ms ?? -1;
    case "cpu": return p.stats?.cpu_ms ?? -1;
    case "memory": return p.stats?.peak_rss_kb ?? -1;
    case "lemmas": return p.stats?.invariant_clauses ?? -1;
    case "evidence": return p.stats?.evidence ?? "";
    case "task": return taskOf(p);
  }
}

/** Heuristic fallback property kind when progress events omit `kind`. */
export const guessKind = (name: string): "assert" | "cover" => (/^(c_|cover)/i.test(name) ? "cover" : "assert");

/** Overlay live `ProveProgress` entries onto the session's properties. */
export function withProgress(props: Property[], prog: ProveProgress | null): ViewProp[] {
  if (!prog) return props;
  const live = new Map(prog.props.map((q) => [q.name, q]));
  const statusOf = ({ name: _, kind: __, engines: ___, ...status }: ProveProgress["props"][number]) => status;
  const known = new Set(props.map((p) => p.name));
  const extra: ViewProp[] = prog.props
    .filter((q) => !known.has(q.name))
    .map((q) => ({ name: q.name, kind: q.kind ?? guessKind(q.name), expr: "", enabled: true, status: statusOf(q), engines: q.engines ?? [], provisional: true }));
  // A property in the run shows the run's engine record (none until it ends).
  const merged: ViewProp[] = props.map((p) => {
    const q = live.get(p.name);
    return q ? { ...p, status: statusOf(q), engines: q.engines ?? [] } : p;
  });
  return extra.length ? [...merged, ...extra] : merged;
}

/** Return the primary CEX or cover trace path for a property, if available. */
export function traceOf(p: ViewProp | null): string | null {
  if (!p || (p.status.status !== "cex" && p.status.status !== "covered")) return null;
  return p.trace ?? null;
}

/** Return the non-vacuity witness trace path for a proven assertion, if available. */
export function witnessTraceOf(p: ViewProp | null): string | null {
  if (!p || p.status.status !== "proven") return null;
  return p.witness_trace ?? null;
}

/** Return either the primary CEX/cover trace or a proven assertion's witness trace. */
export function anyTraceOf(p: ViewProp | null): string | null {
  return traceOf(p) ?? witnessTraceOf(p);
}

/** Return true when a proven assertion was flagged as vacuous. */
export function isVacuousProof(p: ViewProp | null): boolean {
  return Boolean(
    p &&
      p.kind === "assert" &&
      p.status.status === "proven" &&
      p.vacuity &&
      p.vacuity.startsWith("vacuous"),
  );
}

/** Build the explanatory tooltip for a vacuous proof warning badge. */
export function vacuityTooltip(p: ViewProp): string {
  if (p.vacuity === "vacuous-environment") {
    return "Vacuous proof: task assumptions conflict with reset or dead-end — run check_assumptions -conflict";
  }
  return "Vacuous proof: no trace reaches this assertion's antecedent (precondition unreachable) — check assumptions or driving logic";
}

/** Return the status-bar label for the current portfolio prove phase. */
export function phaseLabel(phase?: ProveProgress["phase"] | null): string {
  switch (phase) {
    case "sweep":
      return "Pass 1 sweep";
    case "converge":
      return "Pass 2 converge";
    case "vacuity":
      return "Checking vacuity";
    case "witness":
      return "Generating witness";
    case "proof_core":
      return "Extracting proof core";
    default:
      return "";
  }
}

/** Split a console input into the prefix and the trailing word under Tab completion. */
export function completionWord(cmd: string): { base: string; word: string } {
  const m = cmd.match(/^(.*[\s[{;])?([^\s[{;]*)$/s);
  const base = m?.[1] ?? "";
  return { base, word: cmd.slice(base.length) };
}
/** Active Tab-completion cycle state for the Tcl console input. */
export type Completion = { base: string; matches: string[]; index: number };
/** Apply the initial completion candidates returned by the backend to `cmd`. */
export function startCompletion(cmd: string, matches: string[]): { cmd: string; state: Completion | null } {
  const { base } = completionWord(cmd);
  if (!matches.length) return { cmd, state: null };
  if (matches.length === 1) return { cmd: `${base}${matches[0]} `, state: null };
  return { cmd: base + matches[0], state: { base, matches, index: 0 } };
}
/** Cycle forward (`1`) or backward (`-1`) through an active completion list. */
export function cycleCompletion(c: Completion, dir: 1 | -1): { cmd: string; state: Completion } {
  const n = c.matches.length;
  const index = (((c.index + dir) % n) + n) % n;
  return { cmd: c.base + c.matches[index], state: { ...c, index } };
}

/** Return true if a Tcl command string starts a `prove` or `check_fv` run. */
export const isProveCmd = (script: string) => /^\s*(prove|check_fv)\b/.test(script);

/** Extract unique non-keyword signal identifiers referenced by an SVA expression. */
export function identifiers(expr: string): string[] {
  const skip = new Set(["past", "rose", "fell", "stable", "changed", "posedge", "negedge", "disable", "iff"]);
  return [...new Set(expr.match(/[A-Za-z_][A-Za-z0-9_]*/g) ?? [])].filter((w) => !skip.has(w) && !/^\d/.test(w));
}

/** Best-effort 1-based line lookup for a property without recorded source metadata. */
export function locate(text: string, p: ViewProp | null): number {
  if (!p || !text) return 0;
  const lines = text.split("\n");
  const byName = lines.findIndex((l) => new RegExp(`\\b${p.name}\\b`).test(l));
  if (byName >= 0) return byName + 1;
  const ids = identifiers(p.expr);
  if (!ids.length) return 0;
  const re = new RegExp(`\\b(${ids.join("|")})\\b`);
  return lines.findIndex((l) => re.test(l)) + 1;
}

/** Choose which file to display in the source view for property `p`. */
export function sourceFile(p: ViewProp | null, topFile: string | undefined): string | undefined {
  return p?.source?.file ?? topFile;
}
/** Choose which 1-based line to highlight in `file` for property `p`. */
export function sourceLine(p: ViewProp | null, file: string | undefined, text: string): number {
  if (p?.source && p.source.file === file) return p.source.line;
  return locate(text, p);
}

/** Lightweight parsed ANSI module port entry for fallback hierarchy display. */
export type Port = { dir: string; name: string; width: string };
/** Scan a SystemVerilog module header for ANSI port declarations. */
export function parsePorts(text: string): Port[] {
  const head = text.match(/\bmodule\s+\w+\s*(?:#\s*\([\s\S]*?\)\s*)?\(([\s\S]*?)\)\s*;/);
  if (!head) return [];
  const out: Port[] = [];
  let dir = "";
  let width = "";
  for (const seg of head[1].split(",")) {
    const m = seg.trim().match(/^(input|output|inout)?\s*(?:wire|logic|reg|bit)?\s*(?:signed\s*)?(\[[^\]]+\])?\s*([A-Za-z_]\w*)$/);
    if (!m) continue;
    if (m[1]) {
      dir = m[1];
      width = m[2] ?? "";
    } else if (m[2]) width = m[2];
    if (dir) out.push({ dir, name: m[3], width });
  }
  return out;
}

/** Per-engine aggregate run and win statistics for the Proof Profiler. */
export type EngineSummary = { engine: string; runs: number; wins: number; totalMs: number; meanWinMs: number | null };
/** Aggregate engine runs across a list of properties, sorted by wins then time. */
export function profileSummary(props: { engines?: EngineRun[] }[]): EngineSummary[] {
  const by = new Map<string, { runs: number; wins: number; totalMs: number; winMs: number }>();
  for (const p of props)
    for (const r of p.engines ?? []) {
      const e = by.get(r.engine) ?? { runs: 0, wins: 0, totalMs: 0, winMs: 0 };
      e.runs++;
      e.totalMs += r.ms;
      if (r.outcome === "won") {
        e.wins++;
        e.winMs += r.ms;
      }
      by.set(r.engine, e);
    }
  return [...by]
    .map(([engine, e]) => ({ engine, runs: e.runs, wins: e.wins, totalMs: e.totalMs, meanWinMs: e.wins ? e.winMs / e.wins : null }))
    .sort((a, b) => b.wins - a.wins || a.totalMs - b.totalMs || a.engine.localeCompare(b.engine));
}
/** Normalize `ms` against `maxMs` into `[0, 1]` for profiler bars. */
export const barShare = (ms: number, maxMs: number) => (maxMs > 0 ? Math.max(0, Math.min(1, ms / maxMs)) : 0);
/** Format a millisecond duration as `"41 ms"` or `"1.25 s"`. */
export const msText = (ms: number) => (ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(2)} s`);

/** Build the Design Browser scope tree from snapshot hierarchy or parsed top ports. */
export function designScopes(hierarchy: DesignScope[] | undefined, top: string | null, ports: Port[]): DesignScope[] {
  if (hierarchy?.length) return hierarchy;
  if (!top) return [];
  const width = (w: string) => {
    const m = w.match(/^\[\s*(\d+)\s*:\s*(\d+)\s*\]$/);
    return !w ? 1 : m ? Math.abs(Number(m[1]) - Number(m[2])) + 1 : 0;
  };
  const dir = (d: string) => (d === "input" || d === "output" || d === "inout" ? d : undefined);
  return [{ path: top, name: top, module: top, children: [], signals: ports.map((p) => ({ name: p.name, width: width(p.width), kind: "port" as const, dir: dir(p.dir) })) }];
}
/** Recursively locate a `DesignScope` by hierarchical path. */
export function findScope(scopes: DesignScope[], path: string | null): DesignScope | null {
  for (const s of scopes) {
    if (s.path === path) return s;
    const hit = findScope(s.children, path);
    if (hit) return hit;
  }
  return null;
}
const KIND_SHORT: Record<string, string> = { input: "in", output: "out", inout: "inout", ref: "ref", variable: "var", net: "net", parameter: "param" };
/** Return the compact kind label (`in`, `out`, `var`, `net`, `param`) for a design signal. */
export const signalKind = (s: { kind: string; dir?: string }) => KIND_SHORT[s.kind === "port" ? s.dir ?? "inout" : s.kind] ?? s.kind;

/** Tooltip text shown when the external Surfer waveform viewer is not on PATH. */
export const SURFER_MISSING = "Install Surfer (surfer-project.org) to open traces externally";
