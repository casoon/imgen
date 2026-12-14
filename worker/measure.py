#!/usr/bin/env python3
"""Measurement harness for LOC-001: drives worker/imgen_worker.py over the worker protocol and
writes a JSON report with load time, run time, peak memory, resolution and model/engine version
for every job. It records what the worker reports; it computes nothing and assumes nothing.

Peak memory: `worker_peak_rss_bytes` is the worker's own maximum resident set size at the time
of the answer; `children_peak_rss_bytes` is the maximum over all worker processes as seen by this
harness. Neither is a GPU number: on Apple Silicon the unified memory used by MLX may be only
partly visible as resident memory. Treat the values as lower bounds and say so when quoting them.
The diffusers engine (NVIDIA) additionally reports `worker_peak_vram_bytes`
(`torch.cuda.max_memory_allocated()`: memory allocated by PyTorch, not the CUDA context and not
the allocator's cache), recorded when the worker sends it.

Usage:
  python3 worker/measure.py --engine mflux --model ID --revision REV --params params.json \\
      --job-file jobs.json --out-dir out/ --report report.json [--scoring-csv scoring.csv]

jobs.json: [{"id": "s01-a", "prompt": "...", "width": 1280, "height": 720,
             "references": ["refs/a.png"], "seed": 1, "steps": null}, ...]
"""
import argparse
import csv
import json
import os
import platform
import subprocess
import sys
import time

try:
    import resource
except ImportError:  # Windows has no `resource` module
    resource = None

HERE = os.path.dirname(os.path.abspath(__file__))


class Proc:
    def __init__(self, argv, cwd):
        self.p = subprocess.Popen(
            argv, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1
        )
        self.n = 0

    def call(self, op, **kw):
        self.n += 1
        self.p.stdin.write(json.dumps({"v": 1, "id": self.n, "op": op, **kw}) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        if not line:
            raise SystemExit(f"worker ended during `{op}` (exit {self.p.poll()}); see its stderr")
        r = json.loads(line)
        if not r.get("ok"):
            raise SystemExit(f"worker error on `{op}`: {r.get('error')}")
        return r["result"]


def total_memory_bytes():
    try:
        return os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES")
    except (ValueError, OSError, AttributeError):
        return None


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--engine", choices=["mflux", "diffusers", "fake"], default="mflux")
    ap.add_argument("--model", required=True, help="catalog model id")
    ap.add_argument("--revision", required=True, help="model revision under test")
    ap.add_argument("--params", help="JSON file with the engine params passed to load_model")
    ap.add_argument("--model-path", help="directory of the installed model, if any")
    ap.add_argument("--job-file", help="JSON list of jobs")
    ap.add_argument("--prompt")
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=720)
    ap.add_argument("--reference", action="append", default=[])
    ap.add_argument("--seed", type=int)
    ap.add_argument("--steps", type=int)
    ap.add_argument("--candidates", type=int, default=1, help="images per job (different seeds)")
    ap.add_argument("--work-dir", default=".", help="worker working dir (references are relative to it)")
    ap.add_argument("--out-dir", required=True, help="output dir, relative to --work-dir")
    ap.add_argument("--report", required=True)
    ap.add_argument("--scoring-csv", help="write an empty scoring sheet (PLAN.md section 3)")
    a = ap.parse_args()

    if a.job_file:
        with open(a.job_file, encoding="utf-8") as f:
            jobs = json.load(f)
    elif a.prompt:
        jobs = [{"id": "job", "prompt": a.prompt, "width": a.width, "height": a.height,
                 "references": a.reference, "seed": a.seed, "steps": a.steps}]
    else:
        ap.error("give --job-file or --prompt")
    params = None
    if a.params:
        with open(a.params, encoding="utf-8") as f:
            params = json.load(f)

    os.makedirs(os.path.join(a.work_dir, a.out_dir), exist_ok=True)
    argv = [sys.executable, os.path.join(HERE, "imgen_worker.py"), "--engine", a.engine]
    started = time.time()
    w = Proc(argv, a.work_dir)
    hello = w.call("handshake")
    report = {
        "harness": "imgen worker/measure.py",
        "started_unix": started,
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "python": platform.python_version(),
            "memory_bytes": total_memory_bytes(),
        },
        "worker": hello,
        "model": {"id": a.model, "revision": a.revision, "params": params},
        "load": None,
        "jobs": [],
    }
    if not hello["engine_available"]:
        report["error"] = "engine not installed; nothing was measured"
        json.dump(report, open(a.report, "w"), indent=2)
        raise SystemExit(f"engine {a.engine!r} is not installed; wrote {a.report} without measurements")

    wall = time.monotonic()
    report["load"] = w.call("load_model", model=a.model, revision=a.revision,
                            path=a.model_path, params=params)
    report["load"]["wall_seconds"] = time.monotonic() - wall

    rows = []
    for job in jobs:
        for c in range(a.candidates):
            seed = job.get("seed")
            seed = None if seed is None else seed + c
            out = f"{a.out_dir.rstrip('/')}/{job['id']}-c{c + 1}.png"
            t = time.monotonic()
            r = w.call("generate", job_id=f"{job['id']}-c{c + 1}", prompt=job["prompt"],
                       width=job["width"], height=job["height"], seed=seed,
                       steps=job.get("steps"), references=job.get("references") or [], output=out)
            report["jobs"].append({
                "id": job["id"], "candidate": c + 1, "output": out, "seed": seed,
                "references": job.get("references") or [],
                "width": r["width"], "height": r["height"],
                "run_seconds": r["run_seconds"],
                "wall_seconds": time.monotonic() - t,
                "worker_peak_rss_bytes": r["peak_rss_bytes"],
                "worker_peak_vram_bytes": r.get("peak_vram_bytes"),
            })
            rows.append([job["id"], c + 1, out, "", "", "", "", ""])

    report["health_after"] = w.call("health")  # load_count must be 1 for the whole run
    w.call("shutdown")
    w.p.wait(timeout=30)
    if resource is None:
        report["children_peak_rss_bytes"] = None
    else:
        ru = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        report["children_peak_rss_bytes"] = ru if sys.platform == "darwin" else ru * 1024
    with open(a.report, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2)
    if a.scoring_csv:
        with open(a.scoring_csv, "w", newline="", encoding="utf-8") as f:
            cw = csv.writer(f)
            cw.writerow(["scene", "candidate", "image", "text_0_2", "identity_0_2",
                         "style_0_2", "defects_0_2", "usable"])
            cw.writerows(rows)
    print(f"wrote {a.report} ({len(report['jobs'])} images)")


if __name__ == "__main__":
    main()
