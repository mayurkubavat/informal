"""Shared subprocess, hashing, and host environment helpers for LP paper benchmarks."""

from __future__ import annotations

import hashlib
import os
import platform
import re
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent


def sha256_file(path: Path) -> str:
    """Compute the hexadecimal SHA-256 digest of a file."""
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def run_cmd(cmd: list[str], env: dict[str, str] | None = None, cwd: Path = ROOT) -> str:
    """Run a command synchronously and return its stripped stdout."""
    res = subprocess.run(
        cmd,
        cwd=cwd,
        env=env,
        check=True,
        text=True,
        capture_output=True,
    )
    return res.stdout.strip()


def run_cmd_timed(
    cmd: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: Path = ROOT,
    timeout_s: float = 180.0,
) -> tuple[str, str, float, int]:
    """Run a command and return `(stdout, stderr, wall_ms, peak_rss_kb)`."""
    t0 = time.perf_counter()
    full_cmd = ["/usr/bin/time", "-l", *cmd] if sys.platform == "darwin" else cmd
    res = subprocess.run(
        full_cmd,
        cwd=cwd,
        env=env,
        check=True,
        text=True,
        capture_output=True,
        timeout=timeout_s,
    )
    wall_ms = (time.perf_counter() - t0) * 1000.0
    peak_rss_kb = 0
    if sys.platform == "darwin":
        m = re.search(r"(\d+)\s+maximum resident set size", res.stderr)
        if m:
            peak_rss_kb = int(m.group(1)) // 1024
    return res.stdout, res.stderr, wall_ms, peak_rss_kb


def host_cpu_ram() -> dict[str, Any]:
    """Collect host platform, CPU, and RAM metadata."""
    info: dict[str, Any] = {
        "os": platform.platform(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count() or 0,
    }
    if sys.platform == "darwin":
        for key, sc in [("cpu_brand", "machdep.cpu.brand_string"), ("ram_bytes", "hw.memsize")]:
            try:
                val = run_cmd(["sysctl", "-n", sc])
                info[key] = int(val) if key == "ram_bytes" else val
            except Exception:
                pass
    return info


def collect_env(
    extra: dict[str, Any] | None = None,
    *,
    include_tools_lock: bool = False,
) -> dict[str, Any]:
    """Collect git, Rust, Python, and host provenance metadata for benchmark runs."""
    data: dict[str, Any] = {
        "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "git_commit": run_cmd(["git", "rev-parse", "HEAD"]),
        "git_branch": run_cmd(["git", "rev-parse", "--abbrev-ref", "HEAD"]),
        "rustc": run_cmd(["rustc", "--version"]),
        "python": sys.version.split()[0],
        "host": host_cpu_ram(),
    }
    if include_tools_lock:
        lock_path = ROOT / "tools.lock"
        data["tools_lock"] = lock_path.read_text(encoding="utf-8") if lock_path.is_file() else ""
    if extra:
        data.update(extra)
    return data
