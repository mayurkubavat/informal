#!/usr/bin/env python3
"""Run all standalone next-generation InFormal engine showcase demos.

Emits a unified JSON and Markdown timing and verification table.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import time
from pathlib import Path

DEMOS: list[tuple[str, str, str]] = [
    ("Pulse", "informal-pulse", "pulse_sim"),
    ("TaintSlice", "informal-taint", "taint_demo"),
    ("Cone-IC3", "informal-cone", "cone_demo"),
    ("DiffRepair", "informal-repair", "repair_demo"),
    ("Orbit-IC3", "informal-orbit", "orbit_demo"),
    ("IC3-Sim", "informal-swarm", "ic3_sim_demo"),
    ("PhaseFold", "informal-phase", "phase_demo"),
    ("Split-IC3", "informal-split", "split_demo"),
    ("HotCut", "informal-hotcut", "hotcut_demo"),
    ("PolySEC", "informal-polysec", "polysec_demo"),
    ("kInd", "informal-kind", "kind_demo"),
]


def main() -> int:
    """Run each next-generation engine showcase example and report status."""
    ap = argparse.ArgumentParser(description="Run all InFormal next-gen engine examples")
    ap.add_argument("--jobs", type=int, default=2, help="CARGO_BUILD_JOBS")
    ap.add_argument("--out", type=Path, default=None, help="Optional JSON output path")
    args = ap.parse_args()

    env = os.environ.copy()
    env["CARGO_BUILD_JOBS"] = str(args.jobs)

    rows = []
    failed = 0
    print("| Paper Engine | Crate | Example | Status | Wall (s) |")
    print("| :--- | :--- | :--- | :--- | ---: |")
    for paper_name, crate, example in DEMOS:
        t0 = time.monotonic()
        proc = subprocess.run(
            ["cargo", "run", "--quiet", "-p", crate, "--example", example],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        wall_s = round(time.monotonic() - t0, 3)
        ok = proc.returncode == 0
        if not ok:
            failed += 1
        status = "PASS" if ok else f"FAIL ({proc.returncode})"
        print(f"| **{paper_name}** | `{crate}` | `{example}` | {status} | {wall_s:.3f} |")
        rows.append(
            {
                "engine": paper_name,
                "crate": crate,
                "example": example,
                "ok": ok,
                "wall_s": wall_s,
                "stdout": proc.stdout.strip(),
                "stderr": proc.stderr.strip() if not ok else "",
            }
        )

    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        payload = json.dumps({"demos": rows, "failed": failed}, indent=2) + "\n"
        args.out.write_text(payload, encoding="utf-8")

    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
