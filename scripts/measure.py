#!/usr/bin/env python3
"""Benchmark measurements that can be repeated and published.

    python3 -I scripts/measure.py freeze
        Build this clone's commit (release, --locked) and keep the binary as
        bench/bin/informal-<commit>. Refuses a clone with uncommitted changes.

    python3 -I scripts/measure.py run --binary bench/bin/informal-<commit>
            --models bench/full319.txt --config portfolio --timeout 300
            --mem 16G --repeats 3 [--jobs 1] [--max-outside 0.10]
            [--out bench/measure/<name>]
        Run every model of the list, each in its own cgroup scope with a hard
        memory limit (MemoryMax, no swap), REPEATS times. Before each model it
        measures how busy the machine is outside the harness and waits until
        that is below --max-outside (a fraction of all CPUs); the value goes
        in the run's row. It refuses to start at all on a busy machine.
        --config is "portfolio" (all engines of config/engines.toml racing)
        or an engine name such as ric3 or informal-ic3 (that engine alone).
        Rerunning the same command resumes: finished (model, repeat) pairs
        are skipped. The run directory holds manifest.json (binary hash,
        tools.lock, machine, limits, model list hash) and runs.jsonl.

    python3 -I scripts/measure.py table bench/measure/<a> [bench/measure/<b> ...]
            [--expected bench/hwmcc24/expected.json] [--format md|csv|tex]
        The tables the paper prints, computed from the run directories: per
        configuration the number solved (median over repeats, with the
        lowest and highest), wrong verdicts, PAR-2, and the models solved by
        that configuration only. No number is typed by hand.

A verdict that contradicts the published answer is counted as wrong and
listed; a configuration with a wrong verdict is marked in every table.
"""

import argparse
import concurrent.futures
import datetime
import hashlib
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import threading
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# Each model runs in a scope of its own in rdev.slice, where the box's job
# queue counts it (~/remote-development/doc/queue.md); the harness itself
# waits in the queue as a formal job that reserves every CPU.
SLICE = "rdev.slice"
SCOPE_PREFIX = "informal-measure-"
_seen = {}


def sha256(path):
    """Return the hexadecimal SHA-256 digest of a file."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def git(*args):
    """Run a git subcommand in the repository root and return stripped stdout."""
    proc = subprocess.run(["git", "-C", REPO, *args], capture_output=True, text=True, check=True)
    return proc.stdout.strip()


# How busy the machine is outside the harness -----------------------------


def busy_seconds():
    """Return CPU seconds the whole machine has spent busy since boot."""
    with open("/proc/stat", encoding="utf-8") as fh:
        fields = fh.readline().split()[1:]
    user, nice, system, idle, iowait, irq, softirq, steal = (int(x) for x in fields[:8])
    return (user + nice + system + irq + softirq + steal) / os.sysconf("SC_CLK_TCK")


def own_seconds():
    """Return cumulative CPU seconds used by this harness's cgroup scopes.

    A scope that has ended keeps its last recorded value so the sum only grows.
    """
    uid = os.getuid()
    base = f"/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/{SLICE}"
    try:
        names = [
            n for n in os.listdir(base) if n.startswith(SCOPE_PREFIX) and n.endswith(".scope")
        ]
    except OSError:
        names = []
    for n in names:
        try:
            with open(os.path.join(base, n, "cpu.stat"), encoding="utf-8") as fh:
                for line in fh:
                    if line.startswith("usage_usec "):
                        _seen[n] = int(line.split()[1]) / 1e6
        except OSError:
            pass
    return sum(_seen.values())


def outside(secs=3.0):
    """Measure the fraction of all CPUs busy outside the harness over `secs`."""
    b0, o0 = busy_seconds(), own_seconds()
    time.sleep(secs)
    b1, o1 = busy_seconds(), own_seconds()
    return max(0.0, ((b1 - b0) - (o1 - o0)) / (secs * os.cpu_count()))


def wait_quiet(limit, stop):
    """Wait until external CPU usage drops to `limit`; return `(outside, waited_s)`."""
    t0 = time.time()
    while not stop.is_set():
        ext = outside()
        if ext <= limit:
            return ext, round(time.time() - t0)
        time.sleep(30)
    raise KeyboardInterrupt


# freeze ------------------------------------------------------------------


def freeze(_args):
    """Build a release binary from a clean commit and archive it under `bench/bin/`."""
    if git("status", "--porcelain", "--untracked-files=no"):
        sys.exit("measure: this clone has uncommitted changes; a frozen binary must be a commit")
    commit = git("rev-parse", "--short=7", "HEAD")
    env = dict(os.environ)
    # A queue job's PATH need not hold rustup's directory.
    env["PATH"] = os.path.expanduser("~/.cargo/bin") + os.pathsep + env.get("PATH", "")
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "-p", "informal-cli"],
        cwd=REPO,
        check=True,
        env=env,
    )
    os.makedirs(os.path.join(REPO, "bench/bin"), exist_ok=True)
    dest = os.path.join(REPO, "bench/bin", f"informal-{commit}")
    shutil.copy2(os.path.join(REPO, "target/release/informal"), dest)
    print(f"frozen: {os.path.relpath(dest, REPO)} (sha256 {sha256(dest)[:16]})")


# run ---------------------------------------------------------------------


def mem_bytes(text):
    """Parse a memory limit string such as `'16G'` into bytes."""
    m = re.fullmatch(r"(\d+(?:\.\d+)?)([KMG]?)", text.upper())
    if not m:
        sys.exit(f"measure: --mem {text}: give a size such as 16G")
    mult = {"": 1, "K": 1 << 10, "M": 1 << 20, "G": 1 << 30}[m.group(2)]
    return int(float(m.group(1)) * mult)


def machine():
    """Collect host CPU, memory, kernel, and hostname metadata."""
    with open("/proc/cpuinfo", encoding="utf-8") as fh:
        cpu = next(
            (line.split(":", 1)[1].strip() for line in fh if line.startswith("model name")),
            "?",
        )
    with open("/proc/meminfo", encoding="utf-8") as fh:
        mem = next(int(line.split()[1]) * 1024 for line in fh if line.startswith("MemTotal"))
    return {
        "cpu": cpu,
        "cpus": os.cpu_count(),
        "mem_bytes": mem,
        "kernel": platform.release(),
        "host": platform.node(),
    }


def manifest_for(args, models):
    """Build the reproducible run manifest dictionary for `manifest.json`."""
    lock_path = os.path.join(REPO, "tools.lock")
    if os.path.exists(lock_path):
        with open(lock_path, encoding="utf-8") as fh:
            tools = fh.read()
    else:
        tools = ""
    return {
        "binary": os.path.relpath(os.path.abspath(args.binary), REPO),
        "binary_sha256": sha256(args.binary),
        "config": args.config,
        "timeout_s": args.timeout,
        "mem_limit": args.mem,
        "repeats": args.repeats,
        "jobs": args.jobs,
        "max_outside": args.max_outside,
        "models": os.path.relpath(os.path.abspath(args.models), REPO),
        "models_sha256": hashlib.sha256("\n".join(models).encode()).hexdigest(),
        "model_count": len(models),
        "tools_lock": [line for line in tools.splitlines() if line and not line.startswith("#")],
        "harness_commit": git("rev-parse", "HEAD"),
        "machine": machine(),
    }


def run(args):
    """Execute repeated cgroup-bounded benchmark runs and append results to `runs.jsonl`."""
    with open(args.models, encoding="utf-8") as fh:
        models = [line.strip() for line in fh if line.strip() and not line.startswith("#")]
    missing = [m for m in models if not os.path.exists(os.path.join(REPO, m))]
    if missing:
        sys.exit(f"measure: {len(missing)} models of {args.models} are missing, e.g. {missing[0]}")
    binary = os.path.abspath(args.binary)
    if not os.access(binary, os.X_OK):
        sys.exit(f"measure: {args.binary} is not an executable")
    name = args.out or os.path.join(
        "bench/measure", f"{os.path.basename(binary)}-{args.config}-{args.timeout}s"
    )
    out = os.path.join(REPO, name)
    os.makedirs(out, exist_ok=True)
    man = manifest_for(args, models)
    mpath = os.path.join(out, "manifest.json")
    if os.path.exists(mpath):
        with open(mpath, encoding="utf-8") as fh:
            old = json.load(fh)
        keep = ("binary_sha256", "config", "timeout_s", "mem_limit", "models_sha256", "repeats")
        changed = [k for k in keep if old.get(k) != man[k]]
        if changed:
            sys.exit(
                f"measure: {name} holds a run with other settings "
                f"({', '.join(changed)}); use another --out"
            )
    else:
        man["started"] = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
        with open(mpath, "w", encoding="utf-8") as fh:
            json.dump(man, fh, indent=2)
    db = os.path.join(out, "runs.jsonl")
    done = set()
    if os.path.exists(db):
        with open(db, encoding="utf-8") as fh:
            for line in fh:
                r = json.loads(line)
                done.add((r["model"], r["repeat"]))
    todo = [(m, k) for k in range(1, args.repeats + 1) for m in models if (m, k) not in done]
    print(
        f"measure: {name}: {len(done)} runs done, {len(todo)} to go "
        f"({len(models)} models x {args.repeats} repeats, {args.timeout} s, {args.mem})"
    )
    if not todo:
        return
    ext_cpu = outside()
    if ext_cpu > args.max_outside and not args.wait:
        sys.exit(
            f"measure: the machine is busy: {ext_cpu:.0%} of its CPUs are in use outside this "
            f"harness (limit {args.max_outside:.0%}). Timing runs need a quiet machine; "
            "--wait waits for one."
        )

    budget = round(mem_bytes(args.mem) * 0.9 / (1 << 30), 2)
    high = str(int(mem_bytes(args.mem) * 0.9))
    core6_engines = (
        "informal-bmc,informal-bmc-10,informal-bmc-65,"
        "informal-kind,informal-ic3-mt,informal-kind-ic3"
    )
    presets = {
        "portfolio": ([], {}),
        "inhouse": (["--engines", "/dev/null"], {}),
        "inhouse-nofold": (["--engines", "/dev/null"], {"INFORMAL_FOLD": "0"}),
        "inhouse-nocert": (["--engines", "/dev/null"], {"INFORMAL_NO_CERT": "1"}),
        "inhouse-core6": (["--engines", "/dev/null", "--only", core6_engines], {}),
        "inhouse-core6p2": (["--engines", "/dev/null"], {"INFORMAL_PROFILE": "core6+2"}),
    }
    each, extra_env = presets.get(args.config, (["--each", "--only", args.config], {}))
    run_env = {**os.environ, **extra_env} if extra_env else None
    lock = threading.Lock()
    stop = threading.Event()
    work = os.path.join(out, ".work")

    def one(item):
        model, rep = item
        quiet, waited = wait_quiet(args.max_outside, stop)
        d = os.path.join(work, hashlib.sha256(f"{model}#{rep}".encode()).hexdigest()[:12])
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(os.path.join(d, "m"))
        os.symlink(os.path.join(REPO, model), os.path.join(d, "m", os.path.basename(model)))
        load1 = os.getloadavg()[0]
        unit = f"{SCOPE_PREFIX}{os.getpid()}-{os.path.basename(d)}-{rep}"
        cmd = [
            "systemd-run",
            "--user",
            "--scope",
            "-q",
            f"--slice={SLICE}",
            f"--unit={unit}",
            "-p",
            f"MemoryMax={mem_bytes(args.mem)}",
            "-p",
            f"MemoryHigh={high}",
            "-p",
            "MemorySwapMax=0",
            binary,
            "--mem-gb",
            str(budget),
            "bench",
            os.path.join(d, "m"),
            *each,
            "--timeout",
            str(args.timeout),
            "--jobs",
            "1",
            "--db",
            os.path.join(d, "runs.jsonl"),
        ]
        t0 = time.time()
        p = subprocess.run(cmd, cwd=REPO, capture_output=True, text=True, env=run_env)
        # The scope lives as long as any process in it: an engine child that
        # outlived informal (seen with abc after a portfolio's time limit)
        # would hold its memory and CPU through the following models.
        active = subprocess.run(
            ["systemctl", "--user", "is-active", "--quiet", f"{unit}.scope"],
            check=False,
        )
        leftover = active.returncode == 0
        if leftover:
            subprocess.run(
                ["systemctl", "--user", "kill", "--signal=KILL", f"{unit}.scope"],
                capture_output=True,
                check=False,
            )
            subprocess.run(
                ["systemctl", "--user", "stop", f"{unit}.scope"],
                capture_output=True,
                check=False,
            )
        wall = round((time.time() - t0) * 1000)
        rows = []
        run_db = os.path.join(d, "runs.jsonl")
        if os.path.exists(run_db):
            with open(run_db, encoding="utf-8") as fh:
                rows = [json.loads(line) for line in fh if line.strip()]
        if not rows:
            detail = "killed (memory limit or signal)" if p.returncode else "no result"
            rows = [
                {
                    "verdict": "unknown",
                    "detail": detail,
                    "engine": args.config,
                    "wall_ms": wall,
                    "timeout_ms": args.timeout * 1000,
                }
            ]
        for r in rows:
            r.update({"leftover_killed": leftover})
            r.update(
                {
                    "model": model,
                    "repeat": rep,
                    "config": args.config,
                    "outside_cpu": round(quiet, 3),
                    "waited_s": waited,
                    "load1": round(load1, 2),
                    "exit": p.returncode,
                }
            )
        with lock:
            with open(db, "a", encoding="utf-8") as f:
                for r in rows:
                    f.write(json.dumps(r, sort_keys=True) + "\n")
        shutil.rmtree(d, ignore_errors=True)
        v = rows[0]
        wall_s = v.get("wall_ms", 0) / 1000
        print(f"  {rep}/{args.repeats} {v['verdict']:8} {wall_s:8.1f} s  {model}", flush=True)

    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        try:
            for f in concurrent.futures.as_completed([pool.submit(one, t) for t in todo]):
                f.result()
        except KeyboardInterrupt:
            stop.set()
            pool.shutdown(cancel_futures=True)
            sys.exit("measure: stopped; rerun the same command to resume")
    with open(mpath, encoding="utf-8") as f:
        man = json.load(f)
    man["finished"] = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
    with open(mpath, "w", encoding="utf-8") as f:
        json.dump(man, f, indent=2)
    print(f"measure: done; tables with: python3 -I scripts/measure.py table {name}")


# table -------------------------------------------------------------------


def model_key(path):
    """Strip corpus prefix directories from a model path to obtain its canonical key."""
    return re.sub(r"^.*?/(sample60|extracted|bitlevel/safety)/", "", path)


def summarize(run_dir, expected):
    """Aggregate median solved count, PAR-2, and wrong verdicts for one run directory."""
    with open(os.path.join(run_dir, "manifest.json"), encoding="utf-8") as fh:
        man = json.load(fh)
    with open(os.path.join(run_dir, "runs.jsonl"), encoding="utf-8") as fh:
        rows = [json.loads(line) for line in fh if line.strip()]
    timeout = man["timeout_s"]
    reps = sorted({r["repeat"] for r in rows})
    by = {}  # (model, repeat) -> row (the portfolio writes one row per model)
    for r in rows:
        by[(r["model"], r["repeat"])] = r
    models = sorted({m for m, _ in by})
    solved, par2, wrong = {}, {}, []
    per_model = {}
    for k in reps:
        s, p = 0, 0.0
        for m in models:
            r = by.get((m, k))
            ok = False
            if r and r["verdict"] in ("safe", "unsafe"):
                want = expected.get(model_key(m), {}).get("expected") if expected else None
                if want in ("safe", "unsafe") and want != r["verdict"]:
                    wrong.append((m, k, r["verdict"], want))
                else:
                    ok = True
            t = r["wall_ms"] / 1000 if r else 2 * timeout
            s += ok
            p += t if ok else 2 * timeout
            per_model.setdefault(m, []).append(t if ok else None)
        solved[k], par2[k] = s, p
    # A model counts as solved when most repeats solved it.
    majority = {m for m, ts in per_model.items() if sum(t is not None for t in ts) * 2 > len(ts)}
    return {
        "name": os.path.basename(os.path.normpath(run_dir)),
        "config": man["config"],
        "binary": os.path.basename(man["binary"]),
        "timeout": timeout,
        "mem": man["mem_limit"],
        "models": len(models),
        "repeats": len(reps),
        "complete": len(by) == man["model_count"] * man["repeats"],
        "solved_med": statistics.median(solved.values()),
        "solved_min": min(solved.values()),
        "solved_max": max(solved.values()),
        "par2_med": statistics.median(par2.values()),
        "wrong": wrong,
        "majority": majority,
        "outside_max": max((r.get("outside_cpu", 0) for r in rows), default=0),
    }


def table(args):
    """Render a Markdown, CSV, or LaTeX comparison table across run directories."""
    if args.expected:
        with open(args.expected, encoding="utf-8") as fh:
            expected = json.load(fh)
    else:
        expected = {}
    runs = [summarize(d, expected) for d in args.runs]
    for r in runs:
        if len(runs) > 1:
            others = set().union(*(o["majority"] for o in runs if o is not r))
        else:
            others = set()
        r["unique"] = len(r["majority"] - others)
    head = [
        "configuration",
        "binary",
        "time limit",
        "memory",
        "models",
        "repeats",
        "solved (median)",
        "solved (min-max)",
        "PAR-2 (median, s)",
        "unique",
        "wrong runs",
        "max outside CPU",
    ]
    body = [
        [
            r["config"],
            r["binary"],
            f"{r['timeout']} s",
            r["mem"],
            str(r["models"]),
            str(r["repeats"]),
            f"{r['solved_med']:g}",
            f"{r['solved_min']}-{r['solved_max']}",
            f"{r['par2_med']:.0f}",
            str(r["unique"]) if len(runs) > 1 else "-",
            str(len(r["wrong"])),
            f"{r['outside_max']:.0%}",
        ]
        for r in runs
    ]
    if args.format == "csv":
        print(",".join(head))
        for row in body:
            print(",".join(row))
    elif args.format == "tex":
        print("\\begin{tabular}{" + "l" * 2 + "r" * (len(head) - 2) + "}")
        print(" & ".join(head) + " \\\\ \\hline")
        for row in body:
            print(" & ".join(c.replace("_", "\\_").replace("%", "\\%") for c in row) + " \\\\")
        print("\\end{tabular}")
    else:
        print("| " + " | ".join(head) + " |")
        print("|" + "---|" * len(head))
        for row in body:
            print("| " + " | ".join(row) + " |")
    for r in runs:
        if not r["complete"]:
            print(f"\nnote: {r['name']} is not complete", file=sys.stderr)
        for m, k, got, want in r["wrong"]:
            print(f"WRONG: {r['name']} repeat {k}: {m}: {got}, published {want}", file=sys.stderr)
    return 1 if any(r["wrong"] for r in runs) else 0


def main():
    """CLI entrypoint dispatching `freeze`, `run`, and `table` subcommands."""
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("freeze")
    r = sub.add_parser("run")
    r.add_argument("--binary", required=True)
    r.add_argument("--models", required=True)
    r.add_argument("--config", required=True)
    r.add_argument("--timeout", type=int, required=True)
    r.add_argument("--mem", required=True)
    r.add_argument("--repeats", type=int, default=3)
    r.add_argument("--jobs", type=int, default=1)
    r.add_argument("--max-outside", type=float, default=0.10)
    r.add_argument(
        "--wait", action="store_true", help="wait for a quiet machine instead of refusing"
    )
    r.add_argument("--out")
    t = sub.add_parser("table")
    t.add_argument("runs", nargs="+")
    t.add_argument("--expected")
    t.add_argument("--format", choices=["md", "csv", "tex"], default="md")
    args = ap.parse_args()
    os.chdir(REPO)
    # A run waits in the box's job queue (dvq) when it has one, as a formal
    # job that reserves every CPU: other queued work does not start beside a
    # timing run. The memory sits in the per-model scopes, which the queue
    # counts on their own. DVQ= runs it directly.
    dvq = os.environ.get("DVQ", os.path.expanduser("~/.local/bin/dvq") + " run formal --").split()
    in_queue = bool(os.environ.get("DVQ_CLASS") or os.environ.get("RDEV_JOB_ID"))
    if args.cmd == "run" and dvq and os.access(dvq[0], os.X_OK) and not in_queue:
        env = dict(os.environ)
        env.setdefault("DVQ_CPU", f"{os.cpu_count() * 100}%")
        env.setdefault("DVQ_MEM", "1G")
        argv = [*dvq, sys.executable, "-I", os.path.abspath(__file__), *sys.argv[1:]]
        os.execvpe(dvq[0], argv, env)
    return {"freeze": freeze, "run": run, "table": table}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
