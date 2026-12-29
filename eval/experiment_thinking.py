#!/usr/bin/env python3
"""A/B experiment: local loopback proxy that forwards to the official OpenCode
Go endpoint and injects a JSON request field (e.g. thinking disabled).
No OneSH source change; the API key is forwarded from the incoming request and
never logged. All upstream requests go only to the official OpenCode Go URL.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import run_eval as base
from hard_tasks import TASKS

TARGET = "https://opencode.ai/inference/go/openai/v1/chat/completions"


def start_proxy(inject):
    stats = {"requests": 0, "errors": 0}

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def do_POST(self):
            try:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length)
                body = json.loads(raw)
                body.update(inject)
                headers = {
                    "Authorization": self.headers.get("Authorization", ""),
                    "Content-Type": "application/json",
                    "User-Agent": self.headers.get("User-Agent", "onesh/0.1.0"),
                }
                if self.headers.get("x-opencode-session"):
                    headers["x-opencode-session"] = self.headers["x-opencode-session"]
                req = urllib.request.Request(
                    TARGET,
                    data=json.dumps(body).encode(),
                    headers=headers,
                    method="POST",
                )
                try:
                    with urllib.request.urlopen(req, timeout=600) as up:
                        data = up.read()
                        status = up.status
                        ctype = up.headers.get("Content-Type", "text/event-stream")
                except urllib.error.HTTPError as e:
                    data = e.read()
                    status = e.code
                    ctype = e.headers.get("Content-Type", "application/json")
                    stats["errors"] += 1
                stats["requests"] += 1
                self.send_response(status)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            except Exception as e:
                stats["errors"] += 1
                msg = f"proxy error: {type(e).__name__}".encode()
                try:
                    self.send_response(502)
                    self.send_header("Content-Length", str(len(msg)))
                    self.end_headers()
                    self.wfile.write(msg)
                except Exception:
                    pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    t = threading.Thread(target=server.serve_forever, daemon=True)
    t.start()
    return server, stats


def write_config(cfg_dir: Path, base_url: str):
    (cfg_dir / "onesh").mkdir(parents=True, exist_ok=True)
    (cfg_dir / "onesh" / "config.toml").write_text(
        f'''model = "opencode-go/deepseek-v4.1-flash"

[providers.opencode-go]
base_url = "{base_url}"
api = "openai"
api_key_env = "OPENCODE_API_KEY"
context_limit = 1000000
max_output = 384000
input_cost = 0.15
output_cost = 0.60
cache_read_cost = 0.003
send_reasoning_content = true

[agent]
depth = 1
concurrency = 10

[goal]
judge = "inherit"
max_resumes = 3
stagnation_limit = 3

[compact]
strategy = "auto"
threshold = 0.85
reserve_tokens = 16384
keep_recent_tokens = 32768

[models]
refresh_hours = 24
'''
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--inject", default='{"thinking":{"type":"disabled"}}')
    ap.add_argument("--only", default="")
    ap.add_argument("--out", default=str(base.REPO / "eval" / "results" / "experiment_thinking_disabled.json"))
    ap.add_argument("--logs", default=str(base.REPO / "eval" / "results" / "experiment_thinking_logs"))
    ap.add_argument("--onesh-bin", default=str(base.REPO / "target" / "release" / "onesh"))
    ap.add_argument("--timeout", type=int, default=300)
    args = ap.parse_args()
    if not os.environ.get("OPENCODE_API_KEY"):
        raise SystemExit("OPENCODE_API_KEY is not set")
    inject = json.loads(args.inject)
    only = [s.strip() for s in args.only.split(",") if s.strip()]
    tasks = [t for t in TASKS if not only or any(o in t["id"] or o == t["category"] for o in only)]
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    logs_dir = Path(args.logs)
    logs_dir.mkdir(parents=True, exist_ok=True)
    server, pstats = start_proxy(inject)
    proxy_url = f"http://127.0.0.1:{server.server_port}/v1"
    results = []
    try:
        for task in tasks:
            run_root = Path(tempfile.mkdtemp(prefix=f"onesh-think-{task['id']}-"))
            try:
                wd = run_root / "ws"
                home = run_root / "home"
                wd.mkdir()
                home.mkdir()
                base.ensure_paths(wd, task["files"])
                cfg = run_root / "config"
                write_config(cfg, proxy_url)
                env = {
                    "PATH": "/usr/bin:/bin", "HOME": str(home), "TERM": "dumb",
                    "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8",
                    "XDG_CONFIG_HOME": str(cfg), "XDG_DATA_HOME": str(run_root / "data"),
                    "XDG_STATE_HOME": str(run_root / "state"), "XDG_CACHE_HOME": str(run_root / "cache"),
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
                sess_root = Path(env["XDG_STATE_HOME"]) / "onesh" / "sessions"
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
                    "task": task["id"], "category": task["category"], "inject": inject,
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
    finally:
        server.shutdown()
    summary = {
        "suite": "hard",
        "variant": f"inject={json.dumps(inject)}",
        "model": base.MODEL,
        "inject": inject,
        "runs": len(results),
        "successes": sum(1 for r in results if r["success"]),
        "requests": sum(r["requests"] for r in results),
        "prompt_tokens_total": sum((r["prompt_tokens_total"] or 0) for r in results),
        "miss_input_tokens": sum((r["miss_input_tokens"] or 0) for r in results),
        "cache_hit_tokens": sum((r["cache_hit_tokens"] or 0) for r in results),
        "output_tokens": sum((r["output_tokens"] or 0) for r in results),
        "cost_usd": round(sum((r["cost_usd"] or 0) for r in results), 8),
        "elapsed_total_sec": round(sum(r["elapsed_sec"] for r in results), 3),
        "proxy_requests": pstats["requests"],
        "proxy_errors": pstats["errors"],
        "results": results,
    }
    out_path.write_text(json.dumps(summary, indent=2))
    print(json.dumps({k: v for k, v in summary.items() if k != "results"}, indent=2))


if __name__ == "__main__":
    main()
