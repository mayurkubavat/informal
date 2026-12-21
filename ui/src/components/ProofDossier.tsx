// Warm Archival Lab — Proof Dossier (Option B):
// Editorial, scannable signoff card uniting a property's verdict, SVA expression,
// solver telemetry, Certifaiger certificate / non-vacuity witness, Proof Core / COI,
// and direct actions (Re-prove, Visualize trace, Schematic, Explain CEX).

import {
  bound,
  isVacuousProof,
  memText,
  taskOf,
  time,
  traceOf,
  vacuityTooltip,
  witnessTraceOf,
  type ViewProp,
} from "../model";
import { Status } from "./Glyph";

/** Editorial proof signoff dossier card for the currently selected property. */
export function ProofDossier({
  prop,
  fileName,
  srcPath,
  focusLine,
  idle,
  onProveSelected,
  onOpenTrace,
  onOpenSchematic,
  onOpenSource,
  onExplainCex,
  compact = false,
}: {
  prop: ViewProp | null;
  fileName: string | null | undefined;
  srcPath: string | undefined;
  focusLine: number | undefined;
  idle: boolean;
  onProveSelected: () => void;
  onOpenTrace: (name: string) => void;
  onOpenSchematic: (name: string) => void;
  onOpenSource: () => void;
  onExplainCex: (name: string) => void;
  compact?: boolean;
}) {
  if (!prop) {
    return (
      <p className="empty" data-testid="proof-dossier-empty">
        Select a property to inspect its proof dossier, certificate, core, and source.
      </p>
    );
  }

  const propTrace = traceOf(prop);
  const propWitness = witnessTraceOf(prop);
  const hasTrace = Boolean(propTrace);
  const vacuous = isVacuousProof(prop);
  const isProven = prop.kind === "assert" && prop.status.status === "proven";
  const cert = prop.stats?.certificate ?? null;
  const needed = prop.proof_core?.needed_assumptions ?? [];
  const states = prop.proof_core?.states ?? [];
  const inputs = prop.proof_core?.inputs ?? [];

  return (
    <article
      className={`proof-dossier ${compact ? "compact" : ""}`}
      data-testid="proof-dossier"
      aria-label={`Proof dossier for ${prop.name}`}
    >
      <header className="dossier-head">
        <div className="dossier-title-row">
          <span className="dossier-kind mono">{prop.kind}</span>
          <span className="mono strong dossier-name ellipsis" title={prop.name}>
            {prop.name}
          </span>
          <span className="spacer" />
          <Status p={prop} />
        </div>
        <div className="dossier-subline">
          <span className="mono muted small">Task: {taskOf(prop)}</span>
          {prop.status.engine && (
            <span className="dossier-pill mono" data-testid="dossier-engine">
              {prop.status.engine}
            </span>
          )}
          {cert && (
            <span className="dossier-pill dossier-pill-ok mono" data-testid="dossier-cert-badge" title={cert}>
              ✓ Certifaiger
            </span>
          )}
          {isProven && (
            <span
              className={`dossier-pill ${vacuous ? "dossier-pill-warn" : prop.vacuity === "non-vacuous" ? "dossier-pill-ok" : ""}`}
              data-testid="dossier-vacuity-badge"
              title={vacuous ? vacuityTooltip(prop) : undefined}
            >
              {vacuous
                ? `⚠ ${(prop.vacuity ?? "").replace(/-/g, " ")}`
                : (prop.vacuity ?? "vacuity unchecked").replace(/-/g, " ")}
            </span>
          )}
          {prop.ai && <span className="dossier-pill">AI-added</span>}
        </div>
      </header>

      <pre className="expr dossier-expr">{prop.expr}</pre>

      <div className="dossier-metrics">
        <div className="dossier-stat">
          <span className="dossier-stat-label">Engine</span>
          <span className="dossier-stat-val mono">{prop.status.engine ?? "—"}</span>
        </div>
        <div className="dossier-stat">
          <span className="dossier-stat-label">Bound</span>
          <span className="dossier-stat-val mono">{bound(prop) || "—"}</span>
        </div>
        <div className="dossier-stat">
          <span className="dossier-stat-label">Wall</span>
          <span className="dossier-stat-val mono">{time(prop) || "—"}</span>
        </div>
        <div className="dossier-stat">
          <span className="dossier-stat-label">Source</span>
          <span className="dossier-stat-val mono">
            {fileName ? (
              <button
                type="button"
                className="link mono"
                onClick={onOpenSource}
                title={prop.source ? `${srcPath}:${focusLine}` : "Not recorded; best guess in the top file"}
              >
                {fileName}
                {focusLine ? `:${focusLine}` : ""}
              </button>
            ) : (
              "—"
            )}
          </span>
        </div>
      </div>

      {prop.stats && prop.status.status !== "running" && (
        <div className="dossier-card">
          <div className="dossier-card-head">Solver Telemetry &amp; Evidence</div>
          <dl className="kv">
            <dt title="Process CPU time while the property ran, engine processes included; can exceed the wall time">
              CPU
            </dt>
            <dd className="mono">
              {prop.stats.cpu_ms != null ? `${(prop.stats.cpu_ms / 1000).toFixed(2)}s` : "not measured"}
            </dd>
            <dt title="trace: cycles to the failure or cover; k: k-induction; frames: IC3 frames; bound: BMC bound reached">
              Depth
            </dt>
            <dd className="mono">
              {prop.stats.depth != null ? `${prop.stats.depth} (${prop.stats.depth_kind})` : "not measured"}
              {prop.stats.max_bound != null ? ` · deepest bound ${prop.stats.max_bound}` : ""}
            </dd>
            <dt title="What the winning engine gave">Evidence</dt>
            <dd className="mono">
              {prop.stats.evidence ?? "none given"}
              {prop.stats.invariant_clauses != null
                ? ` · ${prop.stats.invariant_clauses} clause${prop.stats.invariant_clauses === 1 ? "" : "s"}`
                : ""}
            </dd>
            <dt title="Only when the high-water mark rose during this property's run">Peak mem</dt>
            <dd className="mono">
              {prop.stats.peak_rss_kb != null ? memText(prop.stats.peak_rss_kb) : "not measured"}
            </dd>
            {cert && (
              <>
                <dt>Certificate</dt>
                <dd className="mono ellipsis" title={cert}>
                  {cert}
                </dd>
              </>
            )}
          </dl>
        </div>
      )}

      {(propTrace || propWitness || prop.proof_core || !!prop.under_ai?.length) && (
        <div className="dossier-card">
          <div className="dossier-card-head">Trace, Witness &amp; Proof Core</div>
          <dl className="kv">
            {propTrace && (
              <>
                <dt>Trace</dt>
                <dd>
                  <button
                    type="button"
                    className="link mono"
                    onClick={() => onOpenTrace(prop.name)}
                    title="Open in the trace tab"
                  >
                    Trace: {propTrace}
                    {prop.status.depth != null ? ` · ${prop.status.depth + 1} cycles` : ""}
                  </button>
                </dd>
              </>
            )}
            {propWitness && (
              <>
                <dt>Witness</dt>
                <dd>
                  <button
                    type="button"
                    className="link mono"
                    onClick={() => onOpenTrace(prop.name)}
                    title="Open non-vacuity witness waveform"
                  >
                    Witness: {propWitness}
                  </button>
                </dd>
              </>
            )}
            {prop.proof_core && (
              <>
                <dt title="Minimal assumption, state & input cone supporting this proof">Proof core</dt>
                <dd
                  className="proof-core-summary mono"
                  data-testid="dossier-proof-core"
                  title={`Needed assumptions: ${needed.join(", ") || "none"} · States: ${states.join(", ") || "none"} · Inputs: ${inputs.join(", ") || "none"}`}
                >
                  <span>
                    {needed.length} assume{needed.length === 1 ? "" : "s"}
                    {needed.length > 0 ? ` (${needed.join(", ")})` : ""}
                  </span>
                  <span>·</span>
                  <span>
                    {states.length} state{states.length === 1 ? "" : "s"}
                  </span>
                  <span>·</span>
                  <span>
                    {inputs.length} input{inputs.length === 1 ? "" : "s"}
                  </span>
                </dd>
              </>
            )}
            {!!prop.under_ai?.length && (
              <>
                <dt title="AI-added assumptions and cut points that were in the model when this result was found">
                  Under
                </dt>
                <dd className="mono" title={prop.under_ai.join(", ")}>
                  {prop.under_ai.join(", ")} (AI-added)
                </dd>
              </>
            )}
          </dl>
        </div>
      )}

      <div className="details-actions dossier-actions">
        {prop.kind !== "assume" && (
          <button type="button" className="btn" disabled={!idle} onClick={onProveSelected}>
            Re-prove
          </button>
        )}
        <button
          type="button"
          className="btn"
          disabled={!hasTrace}
          title={hasTrace ? `Open ${propTrace}` : "No trace for this result"}
          onClick={() => onOpenTrace(prop.name)}
        >
          Visualize trace
        </button>
        {propWitness && !hasTrace && (
          <button
            type="button"
            className="btn"
            title={`Open witness trace (${propWitness})`}
            onClick={() => onOpenTrace(prop.name)}
          >
            Open witness
          </button>
        )}
        {prop.kind !== "assume" && (
          <button
            type="button"
            className="btn"
            onClick={() => onOpenSchematic(prop.name)}
            title="Open COI & causal schematic"
          >
            Schematic
          </button>
        )}
        {hasTrace && (
          <button
            type="button"
            className="btn dossier-explain-btn"
            onClick={() => onExplainCex(prop.name)}
            title="Run why_cex and launch a synchronized 3-way guided CEX walkthrough"
          >
            ✦ Explain CEX
          </button>
        )}
      </div>
    </article>
  );
}
