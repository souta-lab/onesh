#!/usr/bin/env python3
"""Harder benchmark runner (OneSH vs OMP, 12 tasks, deterministic checks).
Uses eval/hard_tasks.py; reuses isolation/metrics helpers from eval/run_eval.py.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import run_eval as base
from hard_tasks import TASKS


def self_test():
    failures = 0
    for idx, task in enumerate(TASKS):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td) / "ws"
            home = Path(td) / "home"
            wd.mkdir()
            home.mkdir()
            base.ensure_paths(wd, task["files"])
            code0, _, _ = base.run_check(task, wd, home, timeout=120)
            if task.get("expect_initial_fail") and code0 == 0:
                print(f"SELF-TEST FAIL {task['id']}: initial check unexpectedly passed")
                failures += 1
            base.ensure_paths(wd, task["solution_files"])
            code1, out, err = base.run_check(task, wd, home, timeout=120)
            if code1 != 0:
                print(f"SELF-TEST FAIL {task['id']}: solution check failed ({code1})\n{out}\n{err}")
                failures += 1
            else:
                print(f"ok {idx+1:02d} {task['id']} ({task['category']})")
    if failures:
        raise SystemExit(f"{failures} self-test failure(s)")
    print(f"All {len(TASKS)} hard task checks validated.")


def session_diagnostics(run_dir: Path, logs_dir: Path, prefix: str):
    state = run_dir / "onesh" / "state" / "onesh" / "sessions"
    files = list(state.rglob("*.jsonl")) if state.is_dir() else []
    if not files:
        return {"event_count": 0, "compactions": 0, "shell_state_lost": 0,
                "tool_results": 0, "judge_calls": 0, "check_calls": 0,
                "session_copy": None}
    files.sort(key=lambda p: p.stat().st_mtime)
    src = files[-1]
    dst = logs_dir / f"{prefix}.session.jsonl"
    try:
        shutil.copyfile(src, dst)
        events = [json.loads(l) for l in dst.read_text().splitlines() if l.strip()]
    except Exception:
        events = []
    return {
        "event_count": len(events),
        "compactions": sum(1 for e in events if e.get("kind") == "compaction"),
        "shell_state_lost": sum(1 for e in events if e.get("kind") == "shell_state" and e.get("lost")),
        "tool_results": sum(1 for e in events if e.get("kind") == "tool_result"),
        "judge_calls": sum(1 for e in events if e.get("kind") == "judge"),
        "check_calls": sum(1 for e in events if e.get("kind") == "check"),
        "goal_status": next((e.get("status") for e in reversed(events) if e.get("kind") == "goal_status"), None),
        "session_copy": str(dst),
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--runs", type=int, default=2)
    ap.add_argument("--systems", default="onesh,omp")
    ap.add_argument("--only", default="")
    ap.add_argument("--out", default=str(base.REPO / "eval" / "results" / "hard_comparison.json"))
    ap.add_argument("--logs", default=str(base.REPO / "eval" / "results" / "hard_logs"))
    ap.add_argument("--onesh-bin", default=str(base.REPO / "target" / "release" / "onesh"))
    ap.add_argument("--omp-bin", default=shutil.which("omp") or "omp")
    ap.add_argument("--timeout", type=int, default=300)
    ap.add_argument("--force", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return
    if not os.environ.get("OPENCODE_API_KEY"):
        raise SystemExit("OPENCODE_API_KEY is not set in the environment")
    systems = [s.strip() for s in args.systems.split(",") if s.strip()]
    onesh_bin = Path(args.onesh_bin)
    omp_bin = Path(args.omp_bin)
    if "onesh" in systems and not onesh_bin.is_file():
        raise SystemExit(f"onesh binary not found: {onesh_bin}")
    if "omp" in systems and not omp_bin.is_file():
        raise SystemExit(f"omp binary not found: {omp_bin}")
    only = [s.strip() for s in args.only.split(",") if s.strip()]
    tasks = [t for t in TASKS if not only or any(o in t["id"] or o == t["category"] for o in only)]
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    logs_dir = Path(args.logs)
    logs_dir.mkdir(parents=True, exist_ok=True)
    existing = []
    if out_path.is_file() and not args.force:
        try:
            existing = json.loads(out_path.read_text()).get("results", [])
        except Exception:
            existing = []
    completed = {(r["task"], r["system"], r["trial"]) for r in existing}
    results = list(existing)
    total_planned = len(tasks) * args.runs * len(systems)
    done_count = 0
    for ti, task in enumerate(tasks):
        for trial in range(args.runs):
            order = systems if (ti + trial) % 2 == 0 else list(reversed(systems))
            for sysname in order:
                key = (task["id"], sysname, trial)
                if key in completed and not args.force:
                    done_count += 1
                    continue
                run_root = Path(tempfile.mkdtemp(prefix=f"onesh-hard-{task['id']}-{sysname}-{trial}-"))
                try:
                    workdir = run_root / "ws"
                    home = run_root / "home"
                    workdir.mkdir()
                    home.mkdir()
                    base.ensure_paths(workdir, task["files"])
                    run_dir = run_root / "run"
                    run_dir.mkdir()
                    if sysname == "onesh":
                        m = base.onesh_run(onesh_bin, workdir, task, run_dir, timeout=args.timeout)
                    else:
                        m = base.omp_run(omp_bin, workdir, task, run_dir, timeout=args.timeout)
                    diag = session_diagnostics(run_dir, logs_dir, f"{task['id']}.{sysname}.t{trial}") if sysname == "onesh" else {}
                    check_code, check_out, check_err = base.run_check(task, workdir, home, timeout=180)
                    log_path = logs_dir / f"{task['id']}.{sysname}.t{trial}.json"
                    log_path.write_text(json.dumps({
                        "task": task["id"], "system": sysname, "trial": trial,
                        "metrics": {k: v for k, v in m.items() if k not in ("stdout", "stderr")},
                        "stdout": m.get("stdout"), "stderr": m.get("stderr"),
                        "check_exit": check_code, "check_stdout": check_out, "check_stderr": check_err,
                        "session_diagnostics": diag,
                    }, indent=2))
                    rec = {
                        "task": task["id"], "category": task["category"], "trial": trial,
                        "system": sysname, "order_index": order.index(sysname),
                        "check_passed": check_code == 0, "check_exit": check_code,
                        "success": check_code == 0 and m["exit_code"] == 0 and not m["timed_out"],
                        "log_path": str(log_path),
                    }
                    rec.update({k: v for k, v in m.items() if k not in ("stdout", "stderr", "args")})
                    rec.update({f"diag_{k}": v for k, v in diag.items() if k != "session_copy"})
                    results.append(rec)
                    existing.append(rec)
                    completed.add(key)
                    out_path.write_text(json.dumps({
                        "suite": "hard", "model": base.MODEL, "endpoint": base.OPENCODE_GO_URL,
                        "runs_per_task": args.runs, "summary": base.summarize(results), "results": results,
                    }, indent=2))
                    done_count += 1
                    status = "PASS" if rec["success"] else "FAIL"
                    print(f"[{done_count}/{total_planned}] {task['id']} trial={trial} {sysname} {status} check={check_code} exit={m['exit_code']} {m['elapsed_sec']}s req={m['requests']} miss={m['miss_input_tokens']} hit={m['cache_hit_tokens']} tools={m.get('tool_calls')} comp={diag.get('compactions')} agent={m.get('used_agent_cli')} instr={m.get('used_instructions_cli')}", flush=True)
                finally:
                    shutil.rmtree(run_root, ignore_errors=True)
    final = {
        "suite": "hard", "model": base.MODEL, "endpoint": base.OPENCODE_GO_URL,
        "runs_per_task": args.runs, "summary": base.summarize(results), "results": results,
    }
    out_path.write_text(json.dumps(final, indent=2))
    print(json.dumps(final["summary"], indent=2))


if __name__ == "__main__":
    main()
