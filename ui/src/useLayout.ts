import { useCallback, useEffect, useState } from "react";
import { DEFAULT_HIDDEN, OPTIONAL_COLS, type BottomTab, type Center, type ColKey, type LeftTab } from "./model";

/** localStorage key for persisted workbench dock layout. */
export const LAYOUT_KEY = "informal-layout";
/** Minimum allowed left sidebar width in pixels. */
export const LEFT_MIN = 160;
/** Maximum allowed left sidebar width in pixels. */
export const LEFT_MAX = 480;
const BOTTOM_MIN = 120;
/** Default bottom dock height in pixels. */
export const BOTTOM_DEFAULT = 250;

/** Persisted workbench dock dimensions, active tabs, and hidden table columns. */
export type Layout = {
  /** null = CSS default (236px, 200px on narrow windows) until the user drags. */
  leftW: number | null;
  bottomH: number;
  leftOpen: boolean;
  left: LeftTab;
  center: Center;
  bottom: BottomTab;
  /** The Profiler dock tab is shown (Tools > Proof profiler, Ctrl+5). */
  profiler: boolean;
  /** Property table columns the user hid (View > Columns). */
  hidden: ColKey[];
};

/** Default workbench layout used when no valid layout is persisted. */
export const DEFAULT_LAYOUT: Layout = { leftW: null, bottomH: BOTTOM_DEFAULT, leftOpen: true, left: "tasks", center: "table", bottom: "console", profiler: false, hidden: DEFAULT_HIDDEN };

/** Clamp a proposed left sidebar width into `[LEFT_MIN, LEFT_MAX]`. */
export const clampLeft = (w: number) => Math.round(Math.max(LEFT_MIN, Math.min(LEFT_MAX, w)));
/** Clamp a proposed bottom dock height to `[120, 65% of viewport]`. */
export const clampBottom = (h: number, viewH: number) => Math.round(Math.max(BOTTOM_MIN, Math.min(viewH * 0.65, h)));

const pick = <T extends string>(v: unknown, ok: readonly T[], d: T): T => (ok.includes(v as T) ? (v as T) : d);
const num = (v: unknown) => typeof v === "number" && Number.isFinite(v);

/** Parse a persisted JSON layout string, falling back field-by-field to [`DEFAULT_LAYOUT`]. */
export function parseLayout(raw: string | null, viewH: number): Layout {
  let o: Record<string, unknown> = {};
  try {
    const v = raw ? JSON.parse(raw) : {};
    if (v && typeof v === "object" && !Array.isArray(v)) o = v;
  } catch {
    /* corrupt: use defaults */
  }
  const d = DEFAULT_LAYOUT;
  return {
    leftW: num(o.leftW) ? clampLeft(o.leftW as number) : d.leftW,
    bottomH: num(o.bottomH) ? clampBottom(o.bottomH as number, viewH) : d.bottomH,
    leftOpen: typeof o.leftOpen === "boolean" ? o.leftOpen : d.leftOpen,
    left: pick(o.left, ["tasks", "design"] as const, d.left),
    center: pick(o.center, ["table", "source"] as const, d.center),
    bottom: o.profiler === true || o.bottom !== "profiler" ? pick(o.bottom, ["console", "details", "messages", "log", "profiler", "info"] as const, d.bottom) : d.bottom,
    profiler: typeof o.profiler === "boolean" ? o.profiler : d.profiler,
    hidden: Array.isArray(o.hidden) ? OPTIONAL_COLS.map((c) => c.key).filter((k) => (o.hidden as unknown[]).includes(k)) : d.hidden,
  };
}

type Update<T> = T | ((prev: T) => T);

/** React hook managing persisted workbench dock layout state in `localStorage`. */
export function useLayout() {
  const [layout, setLayout] = useState<Layout>(() => {
    try {
      return parseLayout(localStorage.getItem(LAYOUT_KEY), window.innerHeight);
    } catch {
      return DEFAULT_LAYOUT;
    }
  });
  useEffect(() => {
    try {
      localStorage.setItem(LAYOUT_KEY, JSON.stringify(layout));
    } catch {
      /* storage unavailable */
    }
  }, [layout]);
  const set = useCallback(
    <K extends keyof Layout>(k: K) =>
      (v: Update<Layout[K]>) =>
        setLayout((l) => ({ ...l, [k]: typeof v === "function" ? (v as (p: Layout[K]) => Layout[K])(l[k]) : v })),
    [],
  );
  return { layout, set };
}
