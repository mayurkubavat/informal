#!/usr/bin/env python3
"""Reproducible A/B engine benchmark runner for InFormal (engines/BENCHMARKING.md).

Invokes `informal check <model> --only <engine> --timeout <S> --json` over all
`.btor2`, `.aig`, and `.aag` models in `--suite`, verifies zero contradicting
verdicts across engines, computes PAR-2 scores, and prints an arXiv-ready
Markdown comparison table (plus optional JSON dump).
"""

from __future__ import annotations

import argparse
import json
import statistics
import subprocess
import sys
import time
from pathlib import Path
from typing import Any


def discover_models(suite: Path) -> list[Path]:
    """Return sorted `.btor2`, `.aig`, and `.aag` model files under `suite`."""
    exts = {".btor2", ".aig", ".aag"}
    return [p for p in sorted(suite.rglob("*")) if p.is_file() and p.suffix.lower() in exts]


def _extract_json_payload(raw_out: str) -> dict[str, Any] | None:
    """Extract the first JSON object from stdout, tolerating leading/trailing text."""
    decoder = json.JSONDecoder()
    idx = 0
    while True:
        brace = raw_out.find("{", idx)
        if brace < 0:
            return None
        try:
            obj, _ = decoder.raw_decode(raw_out, brace)
            if isinstance(obj, dict):
                return obj
        except json.JSONDecodeError:
            pass
        idx = brace + 1


def run_one(
    binary: Path,
    model: Path,
    model_key: str,
    engine: str,
    timeout_s: int,
    cert_dir: Path | None,
) -> dict[str, Any]:
    """Run one engine against one model and return a normalized result record."""
    cmd = [
        str(binary),
        "check",
        str(model),
        "--only",
        engine,
        "--timeout",
        str(timeout_s),
        "--json",
    ]
    if cert_dir is not None:
        eng_cert = cert_dir / engine
        eng_cert.mkdir(parents=True, exist_ok=True)
        cmd.extend(["--certificate", str(eng_cert)])

    t0 = time.monotonic()
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout_s + 15,
            check=False,
        )
        wall_s = time.monotonic() - t0
    except subprocess.TimeoutExpired:
        return {
            "model": model_key,
            "engine": engine,
            "verdict": "unknown",
            "reason": "harness-timeout",
            "wall_s": float(timeout_s),
            "par2_s": float(2 * timeout_s),
        }

    verdict = "unknown"
    reason = ""
    raw_out = proc.stdout.strip()
    payload = _extract_json_payload(raw_out) if raw_out else None
    if payload is not None:
        v = payload.get("verdict")
        if isinstance(v, str):
            verdict = v.lower()
        elif isinstance(v, dict):
            if "Safe" in v or "safe" in v:
                verdict = "safe"
            elif "Unsafe" in v or "unsafe" in v:
                verdict = "unsafe"
            elif "Unknown" in v or "unknown" in v:
                verdict = "unknown"
                reason = str(v)

    solved = verdict in {"safe", "unsafe"}
    return {
        "model": model_key,
        "engine": engine,
        "verdict": verdict,
        "reason": reason,
        "wall_s": round(wall_s, 4),
        "par2_s": round(wall_s if solved else float(2 * timeout_s), 4),
        "exit_code": proc.returncode,
    }


def main() -> int:
    """CLI entrypoint for running A/B engine benchmarks."""
    ap = argparse.ArgumentParser(description="InFormal reproducible A/B engine benchmark harness")
    ap.add_argument(
        "--bin",
        type=Path,
        default=Path("target/debug/informal"),
        help="Path to informal binary",
    )
    ap.add_argument(
        "--suite",
        type=Path,
        required=True,
        help="Directory of .btor2/.aig/.aag models",
    )
    ap.add_argument("--engines", type=str, required=True, help="Comma-separated engine IDs")
    ap.add_argument("--timeout", type=int, default=15, help="Per-model wall timeout in seconds")
    ap.add_argument(
        "--cert-dir",
        type=Path,
        default=None,
        help="Optional certificate output directory",
    )
    ap.add_argument("--out", type=Path, default=None, help="Optional JSON summary output path")
    args = ap.parse_args()

    if not args.bin.exists():
        print(f"error: informal binary not found: {args.bin}", file=sys.stderr)
        return 1
    models = discover_models(args.suite)
    if not models:
        print(f"error: no .btor2/.aig/.aag models found under {args.suite}", file=sys.stderr)
        return 1
    engines = [e.strip() for e in args.engines.split(",") if e.strip()]

    model_keys = {m: m.relative_to(args.suite).as_posix() for m in models}
    records: list[dict[str, Any]] = []
    per_model_verdicts: dict[str, set[str]] = {k: set() for k in model_keys.values()}

    for eng in engines:
        for m in models:
            key = model_keys[m]
            rec = run_one(args.bin, m, key, eng, args.timeout, args.cert_dir)
            records.append(rec)
            if rec["verdict"] in {"safe", "unsafe"}:
                per_model_verdicts[key].add(rec["verdict"])

    contradictions = [m for m, vs in per_model_verdicts.items() if len(vs) > 1]

    print(
        f"\n### InFormal Engine Benchmark (`{args.suite}`, {len(models)} models, "
        f"timeout={args.timeout}s)\n"
    )
    print("| Engine | Solved | Safe | Unsafe | Unknown | PAR-2 (s) | Median Solved (s) |")
    print("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |")

    summary: dict[str, Any] = {
        "suite": str(args.suite),
        "model_count": len(models),
        "timeout_s": args.timeout,
        "contradictions": contradictions,
        "engines": {},
        "records": records,
    }

    for eng in engines:
        rows = [r for r in records if r["engine"] == eng]
        safe = sum(1 for r in rows if r["verdict"] == "safe")
        unsafe = sum(1 for r in rows if r["verdict"] == "unsafe")
        solved_times = [r["wall_s"] for r in rows if r["verdict"] in {"safe", "unsafe"}]
        solved = safe + unsafe
        unknown = len(rows) - solved
        par2 = round(sum(r["par2_s"] for r in rows), 3)
        med = round(statistics.median(solved_times), 4) if solved_times else None
        med_str = f"{med:.4f}" if med is not None else "-"
        print(
            f"| `{eng}` | {solved}/{len(rows)} | {safe} | {unsafe} | {unknown} "
            f"| {par2:.3f} | {med_str} |"
        )
        summary["engines"][eng] = {
            "solved": solved,
            "total": len(rows),
            "safe": safe,
            "unsafe": unsafe,
            "unknown": unknown,
            "par2_s": par2,
            "median_solved_s": med,
        }

    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

    if contradictions:
        print(f"\nERROR: contradicting verdicts across engines: {contradictions}", file=sys.stderr)
        return 2
    print("\nContradictions: 0 (PASS)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
