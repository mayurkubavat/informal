/** Shared pure utility helpers for XML escaping, Tcl word quoting, and memory formatting. */

/**
 * Escape XML/SVG special characters (`&`, `<`, `>`, `"`) for safe text
 * and double-quoted attribute interpolation in generated SVG markup.
 */
export function escapeXml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

/**
 * Quote a property, signal, task, or path string as one literal Tcl 8.6 word.
 *
 * Plain identifier/path tokens (that do not begin with `-`) are returned as-is.
 * Strings without `{`, `}`, `\`, or newlines are braced (`{...}`); strings
 * containing braces, backslashes, or newlines are double-quoted with Tcl
 * metacharacters backslash-escaped so brace injection is impossible.
 */
export function tclWord(name: string): string {
  if (name.length > 0 && !name.startsWith("-") && /^[A-Za-z0-9_.:/-]+$/.test(name)) {
    return name;
  }
  if (!/[{}\\\r\n]/.test(name)) {
    return `{${name}}`;
  }
  const escaped = name
    .replace(/\\/g, "\\\\")
    .replace(/"/g, '\\"')
    .replace(/\$/g, "\\$")
    .replace(/\[/g, "\\[")
    .replace(/\]/g, "\\]")
    .replace(/\r/g, "\\r")
    .replace(/\n/g, "\\n");
  return `"${escaped}"`;
}

/** Format a kilobyte resident-memory value as human-readable `KiB` or `MiB`. */
export function memText(kb: number): string {
  return kb < 10240 ? `${kb} KiB` : `${(kb / 1024).toFixed(0)} MiB`;
}

const PLAIN_TCL_PROP_RE = /^[^{}\\\s]+$/;

/**
 * Format a single property name for Tcl toggle commands (`{name}` for plain
 * identifiers, falling back to `tclWord` when braces/whitespace/backslashes appear).
 */
export function tclPropArg(name: string): string {
  return PLAIN_TCL_PROP_RE.test(name) ? `{${name}}` : tclWord(name);
}

/**
 * Format a VC Formal `check_fv -property` command for one or more property names,
 * avoiding raw brace injection when any name contains braces, backslashes, or spaces.
 */
export function vcfCheckPropsCmd(names: string[]): string {
  if (names.every((n) => PLAIN_TCL_PROP_RE.test(n))) {
    return `check_fv -property {${names.join(" ")}}`;
  }
  return `check_fv ${names.map((n) => `-property ${tclWord(n)}`).join(" ")}`;
}
