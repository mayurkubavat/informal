// Ask mode helpers: reading the model's answer and turning a suggested
// command into the prompt's pre-filled text. The backend (ui/src-tauri/
// src/ask.rs split_answer) does the same split; this copy serves the
// browser mock and keeps the console's display rules testable.
//
// Safety rule: nothing here runs anything. A suggested command is only put
// on the prompt; the user presses Enter to run it or Esc to discard it.

import { tclWord } from "./utils";
export { tclWord };

/** Console input mode: direct Tcl evaluation or natural-language Ask mode. */
export type InputMode = "tcl" | "ask";

/** Health status of the currently selected Ask-mode LLM provider. */
export interface LlmStatus {
  provider: string;
  model: string;
  ok: boolean;
  error?: string;
}

/** Configured LLM provider entry returned by `llm_providers`. */
export interface LlmProviderEntry {
  name: string;
  kind: string;
  model: string;
  base_url: string;
  selected: boolean;
}

/** Streaming chunk or tool-step payload for `"ask-delta"` and `"ask-step"` events. */
export interface AskDelta {
  id: number;
  text: string;
}

/** Terminal payload for the `"ask-done"` event. */
export interface AskDone {
  id: number;
  command?: string | null;
  explanation: string;
  error?: string | null;
  model?: string;
  first_token_ms?: number | null;
  total_ms?: number;
}

/**
 * Split a model answer into its prose explanation and the contents of its
 * first ```tcl (or untagged) fenced code block.
 */
export function splitAnswer(text: string): { explanation: string; command: string | null } {
  let from = 0;
  for (;;) {
    const at = text.indexOf("```", from);
    if (at < 0) return { explanation: text.trim(), command: null };
    const nl = text.indexOf("\n", at);
    const lineEnd = nl < 0 ? text.length : nl;
    const tag = text.slice(at + 3, lineEnd).trim().toLowerCase();
    if (tag === "" || tag === "tcl") {
      const body = text.slice(Math.min(lineEnd + 1, text.length));
      const end = body.indexOf("```");
      const cmd = (end < 0 ? body : body.slice(0, end)).trim();
      const after = end < 0 ? "" : body.slice(end + 3).trim();
      const explanation = `${text.slice(0, at).trim()} ${after}`.trim();
      return { explanation, command: cmd || null };
    }
    const close = text.indexOf("```", lineEnd);
    if (close < 0) return { explanation: text.trim(), command: null };
    from = close + 3;
  }
}

/**
 * Collapse a multi-line Tcl suggestion into a single prompt line, dropping
 * comment lines and joining braced SVA expressions with spaces.
 */
export function prefill(command: string): string {
  let out = "";
  let depth = 0;
  for (const raw of command.split("\n")) {
    const l = raw.trim();
    if (!l || (depth === 0 && l.startsWith("#"))) continue;
    if (out) out += depth > 0 ? " " : "; ";
    out += l;
    for (let i = 0; i < l.length; i++) {
      if (l[i] === "\\") i++;
      else if (l[i] === "{") depth++;
      else if (l[i] === "}") depth = Math.max(0, depth - 1);
    }
  }
  return out;
}

/** Format a streaming Ask answer into `"ask: "` console lines without fence markers. */
export function askLines(text: string): string[] {
  const lines = text.replace(/\s+$/, "").split("\n");
  return lines.filter((l) => !/^\s*```/.test(l)).map((l) => `ask: ${l}`);
}

/** Format the status-bar label for the active LLM provider. */
export function llmLabel(s: LlmStatus | null): string {
  if (!s) return "LLM: …";
  if (!s.ok) return "LLM: offline";
  return `LLM: ${s.provider}/${s.model}`;
}

/** Build the tooltip text for the Ask mode switch and status-bar LLM item. */
export function llmTip(s: LlmStatus | null): string {
  if (!s) return "Checking the LLM provider…";
  if (!s.ok) return `Ask is unavailable: ${s.error ?? "the LLM provider does not answer"}`;
  return `Ask mode uses ${s.provider} (${s.model}). Click to pick another provider.`;
}
