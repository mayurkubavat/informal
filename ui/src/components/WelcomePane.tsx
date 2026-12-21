// Standalone desktop Launchpad (`WelcomePane`): shown when InFormal starts
// with no elaborated design or properties (`?welcome=1` in browser preview).
// Supports drag-and-drop `.tcl` / `.sv` / `.f` files, one-click actions,
// starter workspaces, recent sessions, shortcuts, and 1-click MCP socket copy.

import { useEffect, useRef, useState } from "react";
import type { AiStatus } from "../backend";
import type { RecentSession } from "../store/workbenchStore";
import { Logo } from "./Logo";

const STARTER_TEMPLATES = [
  {
    id: "counter-fpv",
    title: "Saturating Counter & Witness",
    script: "tests/fpv/counter/counter.jg.tcl",
    desc: "Assertions, reachability covers, CEX trace slicing, and RTL cone schematic.",
  },
  {
    id: "fifo-scoreboard",
    title: "Parameterized Sync FIFO",
    script: "tests/fpv/fifo/fifo.jg.tcl",
    desc: "Data integrity invariants, pointer wrap proofs, and AI assumption proposals.",
  },
  {
    id: "protocol-axi4lite",
    title: "AXI4-Lite Bus Protocol VIP",
    script: "template:axi4lite",
    desc: "1-command formal protocol VIP generation with handshake stability checks.",
  },
  {
    id: "csr-ral-signoff",
    title: "CSR Register Lock & Signoff",
    script: "template:csr",
    desc: "Automated RW/RO/W1C register verification and COI coverage signoff.",
  },
];

const SHORTCUTS = [
  { key: "F5", label: "Prove all properties" },
  { key: "F6", label: "Prove selected property" },
  { key: "⌘K", label: "Open command palette" },
  { key: "F3", label: "Jump to RTL source" },
];

function splitPath(p: string): { base: string; dir: string } {
  const parts = p.split(/[\\/]/);
  const base = parts.pop() || p;
  return { base, dir: parts.join("/") };
}

/** Standalone desktop launchpad shown when no design or property is loaded. */
export function WelcomePane({
  ai,
  recent,
  onOpenScript,
  onOpenPalette,
}: {
  ai: AiStatus | null;
  recent: RecentSession[];
  onOpenScript: (path: string) => void;
  onOpenPalette: () => void;
}) {
  const [dragging, setDragging] = useState(false);
  const [customPath, setCustomPath] = useState("");
  const [copied, setCopied] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
    };
  }, []);

  const mcpCmd = ai?.socket ? `informal mcp --connect ${ai.socket}` : "informal mcp --connect";

  return (
    <div
      className={`welcome-pane ${dragging ? "drag-over" : ""}`}
      onDragOver={(e) => {
        e.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={(e) => {
        e.preventDefault();
        setDragging(false);
        const file = e.dataTransfer.files?.[0];
        if (file) {
          const anyFile = file as File & { path?: string };
          onOpenScript(anyFile.path || file.name);
        }
      }}
    >
      <div className="welcome-card">
        <div className="welcome-hero">
          <Logo size={42} />
          <div className="welcome-hero-copy">
            <h1 className="welcome-title">InFormal</h1>
            <p className="welcome-subtitle">
              Pure-Rust IEEE 1800 Formal Property Verification · Causal Slicing · AI Co-Pilot
            </p>
          </div>
          <span className="spacer" />
          <button
            type="button"
            className="btn welcome-palette-btn"
            onClick={onOpenPalette}
            title="Open Command Palette (Cmd+K / Ctrl+K)"
          >
            Command Palette <kbd className="palette-kbd mono">⌘K</kbd>
          </button>
        </div>

        <form
          className="welcome-open-row"
          onSubmit={(e) => {
            e.preventDefault();
            if (customPath.trim()) onOpenScript(customPath.trim());
          }}
        >
          <input
            ref={inputRef}
            className="welcome-input mono"
            placeholder="Open .tcl run script, .sv file, .f filelist, or drop files anywhere..."
            aria-label="Open script or design path"
            value={customPath}
            onChange={(e) => setCustomPath(e.target.value)}
          />
          <button type="submit" className="btn welcome-primary-btn" disabled={!customPath.trim()}>
            Load Session
          </button>
        </form>

        <div className="welcome-actions" role="group" aria-label="Quick actions">
          <button
            type="button"
            className="welcome-action-tile"
            onClick={() => inputRef.current?.focus()}
          >
            <svg className="welcome-action-ico" width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path d="M2 4.5C2 3.67 2.67 3 3.5 3H6.2L7.7 4.5H12.5C13.33 4.5 14 5.17 14 6V11.5C14 12.33 13.33 13 12.5 13H3.5C2.67 13 2 12.33 2 11.5V4.5Z" stroke="currentColor" strokeWidth="1.25" strokeLinejoin="round" />
            </svg>
            <span className="welcome-action-text">
              <span className="strong">Open Script or Design</span>
              <span className="small muted">Type a .tcl / .f path or drop files</span>
            </span>
          </button>
          <button
            type="button"
            className="welcome-action-tile"
            onClick={() => onOpenScript(STARTER_TEMPLATES[0].script)}
          >
            <svg className="welcome-action-ico" width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path d="M4.5 3.2L12.5 8L4.5 12.8V3.2Z" stroke="currentColor" strokeWidth="1.25" strokeLinejoin="round" />
            </svg>
            <span className="welcome-action-text">
              <span className="strong">Run Counter FPV</span>
              <span className="small muted">Built-in assertions &amp; CEX witness</span>
            </span>
          </button>
          <button
            type="button"
            className="welcome-action-tile"
            onClick={onOpenPalette}
          >
            <svg className="welcome-action-ico" width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <circle cx="7.2" cy="7.2" r="4.4" stroke="currentColor" strokeWidth="1.25" />
              <path d="M10.5 10.5L13.5 13.5" stroke="currentColor" strokeWidth="1.25" strokeLinecap="round" />
            </svg>
            <span className="welcome-action-text">
              <span className="strong">Browse Commands</span>
              <span className="small muted">Proofs, layouts, themes · ⌘K</span>
            </span>
          </button>
        </div>

        <section className="welcome-section" aria-label="Starter workspaces">
          <h2 className="welcome-h2">Quick-Start Workspaces</h2>
          <div className="welcome-templates">
            {STARTER_TEMPLATES.map((t) => (
              <button
                key={t.id}
                type="button"
                className="welcome-tpl-btn"
                onClick={() => onOpenScript(t.script)}
              >
                <span className="welcome-tpl-head">
                  <span className="strong">{t.title}</span>
                  <span className="welcome-tpl-run" aria-hidden="true">Run</span>
                </span>
                <span className="small muted welcome-tpl-desc">{t.desc}</span>
                <span className="mono small dim ellipsis welcome-tpl-path" title={t.script}>{t.script}</span>
              </button>
            ))}
          </div>
        </section>

        <div className="welcome-lower">
          <section className="welcome-section" aria-label="Recent sessions">
            <h2 className="welcome-h2">Recent Sessions</h2>
            {recent.length > 0 ? (
              <div className="welcome-recent-list">
                {recent.slice(0, 5).map((r) => {
                  const { base, dir } = splitPath(r.path);
                  return (
                    <button
                      key={r.path}
                      type="button"
                      className="welcome-recent-item"
                      title={r.path}
                      onClick={() => onOpenScript(r.path)}
                    >
                      <span className="mono small strong ellipsis">{base}</span>
                      {dir && <span className="mono small muted ellipsis">{dir}</span>}
                    </button>
                  );
                })}
              </div>
            ) : (
              <p className="welcome-empty-hint small muted">
                No recent sessions yet. Drop a <code>.tcl</code> or <code>.sv</code> file anywhere, or pick a quick-start workspace above.
              </p>
            )}
          </section>

          <section className="welcome-section" aria-label="Keyboard shortcuts">
            <h2 className="welcome-h2">Keyboard Shortcuts</h2>
            <div className="welcome-shortcuts">
              {SHORTCUTS.map((s) => (
                <div key={s.key} className="welcome-shortcut-row">
                  <span className="small">{s.label}</span>
                  <kbd className="palette-kbd mono">{s.key}</kbd>
                </div>
              ))}
            </div>
          </section>
        </div>

        <section className="welcome-section welcome-ai-box welcome-mcp" aria-label="AI Co-Pilot & MCP connection">
          <div className="welcome-mcp-head">
            <h2 className="welcome-h2">AI Co-Pilot &amp; Antigravity MCP</h2>
            <span className="small muted">
              Drive proofs, inspect <code>why_cex</code> slices, and stream waveforms via <code>ui://informal/workbench.html</code>
            </span>
          </div>
          <div className="welcome-mcp-row">
            <code className="welcome-code" tabIndex={0} aria-label="MCP connect command" title={mcpCmd}>{mcpCmd}</code>
            <button
              type="button"
              className="btn small"
              onClick={() => {
                navigator.clipboard?.writeText(mcpCmd).then(() => {
                  setCopied(true);
                  if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
                  copyTimerRef.current = setTimeout(() => {
                    copyTimerRef.current = null;
                    setCopied(false);
                  }, 1800);
                }).catch(() => {});
              }}
            >
              {copied ? "Copied" : "Copy"}
            </button>
          </div>
        </section>
      </div>
    </div>
  );
}
