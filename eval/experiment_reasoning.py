#!/usr/bin/env python3
"""OneSH-only ablation: re-send assistant reasoning_content across turns or not.
Runs the hard task suite (or subset) once with the current release binary.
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


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--send-reasoning", choices=["true", "false"], default="false")
    ap.add_argument("--only", default="")
    ap.add_argument("--out", default=str(base.REPO / "eval" / "results" / "experiment_reasoning.json"))
    ap.add_argument("--logs", default=str(base.REPO / "eval" / "results" / "experiment_reasoning_logs"))
    ap.add_argument("--onesh-bin", default=str(base.REPO / "target" / "release" / "onesh"))
    ap.add_argument("--timeout", type=int, default=300)
    args = ap.parse_args()
    if not os.environ.get("OPENCODE_API_KEY"):
        raise SystemExit("OPENCODE_API_KEY is not set")
    only = [s.strip() for s in args.only.split(",") if s.strip()]
    tasks = [t for t in TASKS if not only or any(o in t["id"] or o == t["category"] for o in only)]
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    logs_dir = Path(args.logs)
    logs_dir.mkdir(parents=True, exist_ok=True)
    results = []
    for task in tasks:
        run_root = Path(tempfile.mkdtemp(prefix=f"onesh-ablate-{task['id']}-"))
        try:
            wd = run_root / "ws"
            home = run_root / "home"
            wd.mkdir()
            home.mkdir()
            base.ensure_paths(wd, task["files"])
            out_dir = run_root / "run" / "onesh"
            for d in [out_dir / "config", out_dir / "state", out_dir / "cache", out_dir / "data", out_dir / "home"]:
                d.mkdir(parents=True)
            base.write_onesh_config(out_dir / "config")
            cfg_path = out_dir / "config" / "onesh" / "config.toml"
            text = cfg_path.read_text().replace(
                "send_reasoning_content = true",
                f"send_reasoning_content = {args.send_reasoning}",
            )
            cfg_path.write_text(text)
            env = {
                "PATH": "/usr/bin:/bin", "HOME": str(out_dir / "home"), "TERM": "dumb",
                "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8",
                "XDG_CONFIG_HOME": str(out_dir / "config"), "XDG_DATA_HOME": str(out_dir / "data"),
                "XDG_STATE_HOME": str(out_dir / "state"), "XDG_CACHE_HOME": str(out_dir / "cache"),
                "OPENCODE_API_KEY": os.environ["OPENCODE_API_KEY"],
            }
            if task["goal"] is not None:
                (wd / "GOAL.md").write_text(task["goal"] + "\n")
                cli_args = [str(args.onesh_bin), "-C", str(wd), "--goal", "GOAL.md",
                            "--check", task["check"], "--judge", "inherit", "--json"]
            else:
                cli_args = [str(args.onesh_bin), "-C", str(wd), "-p", task["prompt"], "--json"]
            t0 = time.monotonic()
            timed_out = False
            try:
                p = subprocess.run(cli_args, cwd=wd, env=env, capture_output=True, text=True, timeout=args.timeout)
                exit_code, stdout, stderr = p.returncode, p.stdout, p.stderr
            except subprocess.TimeoutExpired as e:
                timed_out = True
                exit_code = 124
                stdout = e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or "")
                stderr = e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
            elapsed = round(time.monotonic() - t0, 3)
            parsed = None
            try:
                parsed = json.loads(stdout.strip())
            except Exception:
                pass
            events = []
            sess_root = out_dir / "state" / "onesh" / "sessions"
            files = sorted(sess_root.rglob("*.jsonl")) if sess_root.is_dir() else []
            if files:
                try:
                    events = [json.loads(l) for l in files[-1].read_text().splitlines() if l.strip()]
                    shutil.copyfile(files[-1], logs_dir / f"{task['id']}.session.jsonl")
                except Exception:
                    events = []
            m = base.normalize_onesh(parsed, events, exit_code, timed_out, elapsed)
            check_code, check_out, check_err = base.run_check(task, wd, home, timeout=180)
            rec = {
                "task": task["id"], "category": task["category"],
                "send_reasoning_content": args.send_reasoning == "true",
                "success": check_code == 0 and exit_code == 0 and not timed_out,
                "check_exit": check_code, "exit_code": exit_code,
                "elapsed_sec": elapsed,
                **{k: v for k, v in m.items() if k not in ("stdout", "stderr")},
            }
            results.append(rec)
            (logs_dir / f"{task['id']}.json").write_text(json.dumps({
                "metrics": rec, "stdout": stdout[-10000:], "stderr": stderr[-10000:],
                "check_stdout": check_out, "check_stderr": check_err,
            }, indent=2))
            print(f"{task['id']:30s} {'PASS' if rec['success'] else 'FAIL'} check={check_code} req={rec['requests']} miss={rec['miss_input_tokens']} out={rec['output_tokens']} cost={rec['cost_usd']} t={elapsed}s", flush=True)
        finally:
            shutil.rmtree(run_root, ignore_errors=True)
    summary = {
        "suite": "hard",
        "variant": f"send_reasoning_content={args.send_reasoning}",
        "model": base.MODEL,
        "send_reasoning_content": args.send_reasoning == "true",
        "runs": len(results),
        "successes": sum(1 for r in results if r["success"]),
        "requests": sum(r["requests"] for r in results),
        "prompt_tokens_total": sum((r["prompt_tokens_total"] or 0) for r in results),
        "miss_input_tokens": sum((r["miss_input_tokens"] or 0) for r in results),
        "cache_hit_tokens": sum((r["cache_hit_tokens"] or 0) for r in results),
        "output_tokens": sum((r["output_tokens"] or 0) for r in results),
        "cost_usd": round(sum((r["cost_usd"] or 0) for r in results), 8),
        "elapsed_total_sec": round(sum(r["elapsed_sec"] for r in results), 3),
        "results": results,
    }
    out_path.write_text(json.dumps(summary, indent=2))
    print(json.dumps({k: v for k, v in summary.items() if k != "results"}, indent=2))


if __name__ == "__main__":
    main()
