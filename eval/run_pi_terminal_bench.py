#!/usr/bin/env python3
"""Docker-free Terminal-Bench-style evaluation using pi-terminal-bench tasks.

Task definitions and verifiers come from:
  https://github.com/latent-variable/pi-terminal-bench (commit pinned below)
Tasks are copied to isolated temp workspaces; verifier test_*.py files are
restored from setup before verification. All harnesses use the same model,
endpoint, prompt and per-task timeout. A task passes only when the agent exits
successfully, changed the workspace, and the upstream verifier exits 0.
"""
import argparse
import concurrent.futures
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run_oss_bench as oss
from run_eval import REPO

SOURCE_REPO = "https://github.com/latent-variable/pi-terminal-bench"
SOURCE_COMMIT = "3ed9d09b2fdb2d05a2af1870eb0ba135f36d031d"
DEFAULT_TASKS_ROOT = "/tmp/harness-tools/pi-terminal-bench/tasks"
# Fixed stratified subset selected before running: Terminal-Bench ports + hard
# + long-context + codegen tasks that need only Python/stdlib and bash.
TASK_NAMES = [
    "games-mahjong-winning-hand",
    "file-operations-heterogeneous-dates",
    "hard-bash-pipeline",
    "hard-concurrent-bug",
    "hard-multi-file-bug",
    "long-context-api-migration",
    "long-context-code-review-fix",
    "codegen-rest-api",
]
DEFAULT_SYSTEMS = ["onesh", "omp", "pi", "pi_freehand", "mini"]
EXTRA_TASK_NAMES = [
    "long-context-test-generation",
    "long-context-data-pipeline",
    "long-context-multi-file-config",
    "codegen-state-machine",
]


def load_tasks(root=None, names=None):
    base = Path(root or os.environ.get("PI_TERMINAL_BENCH_TASKS", DEFAULT_TASKS_ROOT))
    out = []
    for name in (names or TASK_NAMES):
        p = base / f"{name}.json"
        if not p.is_file():
            raise FileNotFoundError(f"missing task json: {p}")
        d = json.loads(p.read_text())
        d["slug"] = name
        d["id"] = name
        d["category"] = d["tags"][0] if d.get("tags") else "task"
        out.append(d)
    return out


def snapshot(ws: Path):
    out = {}
    for p in sorted(ws.rglob("*")):
        if not p.is_file():
            continue
        rel = str(p.relative_to(ws))
        try:
            out[rel] = hashlib.sha256(p.read_bytes()).hexdigest()
        except Exception:
            out[rel] = "unreadable"
    return out


def setup_workspace(task, ws: Path):
    ws.mkdir(parents=True, exist_ok=True)
    for filename, content in task.get("setup_files", {}).items():
        p = ws / filename
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content)


def restore_test_files(task, ws: Path):
    for filename, content in task.get("setup_files", {}).items():
        name = Path(filename).name
        if name.startswith("test_") or name in ("verify_tests.py",):
            p = ws / filename
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content)


def run_verify(task, ws: Path, timeout=60):
    verify = task["verify"].replace("$BENCH_WORK_DIR", str(ws))
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": "/tmp/harness-tools/ptb-home",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    Path(env["HOME"]).mkdir(parents=True, exist_ok=True)
    try:
        p = subprocess.run(["bash", "-lc", verify], cwd=ws, env=env,
                           capture_output=True, text=True, timeout=timeout)
        return p.returncode, p.stdout[-6000:], p.stderr[-6000:]
    except subprocess.TimeoutExpired:
        return 124, "", f"verify timeout after {timeout}s"


def run_one(task, system, trial, ws, run_root, args, initial_snapshot):
    prompt = (
        f"[Benchmark Task: {task['name']}]\n\n"
        f"{task['instruction']}\n\n"
        f"All files are in: {ws}\n"
        "Work only within that directory. Do not modify files outside it."
    )
    fake_task = {"id": task["id"], "slug": task["slug"], "category": task["category"], "prompt": prompt}
    runner = {
        "onesh": lambda: oss.run_onesh(args, fake_task, ws, run_root, trial),
        "omp": lambda: oss.run_omp(args, fake_task, ws, run_root, trial),
        "pi": lambda: oss.run_pi(args, fake_task, ws, run_root, trial, freehand=False),
        "pi_freehand": lambda: oss.run_pi(args, fake_task, ws, run_root, trial, freehand=True),
        "mini": lambda: oss.run_mini(args, fake_task, ws, run_root, trial),
    }[system]
    t0 = time.monotonic()
    try:
        res = runner()
    except Exception as e:
        res = {
            "requests": 0, "tool_calls": 0, "usage_reported": False,
            "miss_input_tokens": 0, "cache_hit_tokens": 0, "prompt_tokens_total": 0,
            "output_tokens": 0, "cost_usd": None, "final_answer": None,
            "stdout": "", "stderr": f"runner error: {type(e).__name__}: {e}",
            "exit_code": 1, "timed_out": False, "elapsed_sec": round(time.monotonic() - t0, 3),
        }
    elapsed = res.get("elapsed_sec") or round(time.monotonic() - t0, 3)
    restore_test_files(task, ws)
    after = snapshot(ws)
    changed = after != initial_snapshot
    check_rc, check_out, check_err = run_verify(task, ws)
    success = bool(changed and check_rc == 0 and (res.get("exit_code") == 0) and not res.get("timed_out"))
    miss = res.get("miss_input_tokens") or 0
    hit = res.get("cache_hit_tokens") or 0
    out = res.get("output_tokens") or 0
    cost = res.get("cost_usd")
    if cost is None and (miss or hit or out):
        cost = oss.uniform_cost(miss, hit, out)
    rec = {
        "task": task["id"], "category": task["category"], "system": system,
        "trial": trial, "success": success, "check_exit": check_rc,
        "exit_code": res.get("exit_code"), "timed_out": bool(res.get("timed_out")),
        "changed_files": changed,
        "elapsed_sec": round(elapsed, 3),
        "requests": res.get("requests") or 0,
        "tool_calls": res.get("tool_calls") or 0,
        "usage_reported": bool(res.get("usage_reported")),
        "cache_reported": bool(res.get("cache_reported")),
        "prompt_tokens_total": res.get("prompt_tokens_total") or 0,
        "miss_input_tokens": miss,
        "cache_hit_tokens": hit,
        "output_tokens": out,
        "cost_usd": cost,
        "final_answer_preview": (res.get("final_answer") or "")[:500],
        "check_stdout_tail": check_out[-2000:],
        "check_stderr_tail": check_err[-2000:],
    }
    log_obj = {
        "metrics": rec,
        "stdout": oss.trunc(res.get("stdout", "")),
        "stderr": oss.trunc(res.get("stderr", "")),
        "check_stdout": check_out,
        "check_stderr": check_err,
    }
    extras = {}
    for key, suffix in (("session_log", ".session.jsonl"), ("trajectory", ".traj.json")):
        val = res.get(key)
        if isinstance(val, str) and val:
            extras[key] = (suffix, val)
    return rec, log_obj, extras


TASK_LOCKS = {}
TASK_LOCKS_GUARD = threading.Lock()


def _task_lock(task_id):
    with TASK_LOCKS_GUARD:
        lock = TASK_LOCKS.get(task_id)
        if lock is None:
            lock = threading.Lock()
            TASK_LOCKS[task_id] = lock
        return lock


def worker(payload):
    task, system, trial, args, logs_dir = payload
    with _task_lock(task["id"]):
        run_root = Path(tempfile.mkdtemp(prefix=f"ptb-{system}-{task['slug']}-"))
        try:
            ws = run_root / "ws"
            setup_workspace(task, ws)
            initial_snapshot = snapshot(ws)
            rec, log_obj, extras = run_one(task, system, trial, ws, run_root, args, initial_snapshot)
            for key, (suffix, val) in extras.items():
                ep = logs_dir / f"{task['id']}.{system}.t{trial}{suffix}"
                ep.write_text(oss.trunc(val, 2_000_000))
                log_obj[key + "_path"] = str(ep)
            log_path = logs_dir / f"{task['id']}.{system}.t{trial}.json"
            log_obj["metrics"] = rec
            log_path.write_text(json.dumps(log_obj, indent=2))
            rec["log_path"] = str(log_path)
            return rec
        finally:
            shutil.rmtree(run_root, ignore_errors=True)


def self_test(tasks):
    for task in tasks:
        with tempfile.TemporaryDirectory(prefix="ptb-selftest-") as td:
            ws = Path(td) / "ws"
            setup_workspace(task, ws)
            rc, out, err = run_verify(task, ws, timeout=60)
            if rc == 0:
                raise AssertionError(f"{task['id']} initial workspace unexpectedly passes verifier")
            print(f"ok {task['id']} initial verifier rc={rc}")
    print(f"All {len(tasks)} pi-terminal-bench task verifiers fail on initial setup.")
    return 0


def summarize(results):
    # same cross-system metrics as oss runner
    return oss.summarize(results)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--systems", default=",".join(DEFAULT_SYSTEMS))
    ap.add_argument("--runs", type=int, default=1)
    ap.add_argument("--only", default="")
    ap.add_argument("--workers", type=int, default=2)
    ap.add_argument("--timeout", type=int, default=180)
    ap.add_argument("--tasks-root", default=None)
    ap.add_argument("--include-extra", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--out", default=str(REPO / "eval" / "results" / "pi_terminal_bench.json"))
    ap.add_argument("--logs", default=str(REPO / "eval" / "results" / "pi_terminal_bench_logs"))
    ap.add_argument("--fresh", action="store_true")
    ap.add_argument("--onesh-bin", default=str(REPO / "target" / "release" / "onesh"))
    ap.add_argument("--omp-bin", default=shutil.which("omp") or str(Path.home() / ".local" / "bin" / "omp"))
    ap.add_argument("--pi-bin", default=oss.DEFAULT_PI_BIN)
    ap.add_argument("--pi-freehand", default=oss.DEFAULT_PI_FREEHAND)
    ap.add_argument("--mini-bin", default=oss.DEFAULT_MINI_BIN)
    ap.add_argument("--mini-config", default=oss.DEFAULT_MINI_CONFIG)
    ap.add_argument("--onesh-extra-config", default="")
    ap.add_argument("--onesh-provider-lines", default="")
    args = ap.parse_args()
    names = TASK_NAMES + (EXTRA_TASK_NAMES if args.include_extra else [])
    if args.self_test:
        raise SystemExit(self_test(load_tasks(args.tasks_root, names)))
    if not os.environ.get("OPENCODE_API_KEY"):
        raise SystemExit("OPENCODE_API_KEY is not set")
    systems = [s.strip() for s in args.systems.split(",") if s.strip()]
    for s in systems:
        if s not in DEFAULT_SYSTEMS:
            raise SystemExit(f"unknown system {s}")
    tasks = load_tasks(args.tasks_root, names)
    only = [s.strip() for s in args.only.split(",") if s.strip()]
    if only:
        tasks = [t for t in tasks if any(o in t["id"] for o in only)]
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    logs_dir = Path(args.logs)
    logs_dir.mkdir(parents=True, exist_ok=True)
    if args.fresh:
        for p in logs_dir.glob("*"):
            if p.is_file():
                p.unlink()
        if out_path.exists():
            out_path.unlink()
    results = []
    if out_path.exists():
        try:
            results = json.loads(out_path.read_text()).get("results", [])
        except Exception:
            results = []
    done = {(r["task"], r["system"], r["trial"]) for r in results}
    groups = []
    for trial in range(args.runs):
        for ti, task in enumerate(tasks):
            order = systems[(ti + trial) % len(systems):] + systems[:(ti + trial) % len(systems)]
            pending = [s for s in order if (task["id"], s, trial) not in done]
            if pending:
                groups.append((task, trial, pending, args, logs_dir))

    def run_group(group):
        task, trial, pending, gargs, glogs = group
        out_recs = []
        for s in pending:
            rec = worker((task, s, trial, gargs, glogs))
            out_recs.append(rec)
        return out_recs

    import concurrent.futures
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(run_group, g) for g in groups]
        for fut in concurrent.futures.as_completed(futs):
            for rec in fut.result():
                results.append(rec)
                done.add((rec["task"], rec["system"], rec["trial"]))
                print(f"{rec['task']:40s} {rec['system']:12s} t{rec['trial']} "
                      f"{'PASS' if rec['success'] else 'FAIL'} check={rec['check_exit']} exit={rec['exit_code']} "
                      f"req={rec['requests']} miss={rec['miss_input_tokens']} out={rec['output_tokens']} "
                      f"cost=${(rec['cost_usd'] or 0):.5f} t={rec['elapsed_sec']}s", flush=True)
            payload = {
                "suite": "pi_terminal_bench_subset",
                "source": SOURCE_REPO,
                "source_commit": SOURCE_COMMIT,
                "tasks": TASK_NAMES,
                "model": oss.MODEL, "endpoint": oss.API_ENDPOINT,
                "pricing_usd_per_million": {"miss_input": oss.INPUT_COST, "output": oss.OUTPUT_COST, "cache_read": oss.CACHE_READ_COST},
                "runs": len(results), "results": results,
                "summary": summarize(results),
            }
            out_path.write_text(json.dumps(payload, indent=2))
    payload = {
        "suite": "pi_terminal_bench_subset",
        "source": SOURCE_REPO,
        "source_commit": SOURCE_COMMIT,
        "tasks": TASK_NAMES,
        "model": oss.MODEL, "endpoint": oss.API_ENDPOINT,
        "pricing_usd_per_million": {"miss_input": oss.INPUT_COST, "output": oss.OUTPUT_COST, "cache_read": oss.CACHE_READ_COST},
        "runs": len(results), "results": results,
        "summary": summarize(results),
    }
    out_path.write_text(json.dumps(payload, indent=2))
    print(json.dumps(payload["summary"], indent=2))


if __name__ == "__main__":
    main()
