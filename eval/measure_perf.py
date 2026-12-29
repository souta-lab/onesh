#!/usr/bin/env python3
"""Measure OneSH startup latency, waiting RSS, and (with --live) fixed prompt
overhead vs OMP using the official OpenCode Go endpoint.

Local measurements use a tiny local mock HTTP server and do not call external
APIs. --live makes two tiny real requests (one per system) using the existing
OPENCODE_API_KEY from the environment; the key is never printed or stored.
"""
import argparse
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
OPENCODE_GO_MODEL = "opencode-go/deepseek-v4.1-flash"


def make_mock_server():
    times = []
    slow_mode = {"enabled": False, "received": threading.Event()}
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            _ = self.rfile.read(length)
            with lock:
                times.append(time.monotonic())
            if slow_mode["enabled"]:
                slow_mode["received"].set()
                time.sleep(2.0)
            body = (
                'data: {"choices":[{"index":0,"delta":{"content":"OK"},"finish_reason":null}]}\n\n'
                'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n'
                'data: {"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11,"prompt_cache_hit_tokens":0,"prompt_cache_miss_tokens":10}}\n\n'
                "data: [DONE]\n\n"
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except BrokenPipeError:
                pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, times, slow_mode


def write_config(root: Path, base_url: str):
    cfg = root / "config" / "onesh"
    cfg.mkdir(parents=True, exist_ok=True)
    (cfg / "config.toml").write_text(
        f'''model = "mock/mock-model"

[providers.mock]
base_url = "{base_url}"
api = "openai"
auth = "none"
context_limit = 64000
send_reasoning_content = false

[models]
refresh_hours = 0

[models.overrides."mock/mock-model"]
context_limit = 64000
max_output = 4096
input_cost = 0.15
output_cost = 0.60
cache_read_cost = 0.003

[agent]
depth = 1
concurrency = 10
'''
    )


def env_for(root: Path):
    return {
        "PATH": "/usr/bin:/bin",
        "HOME": str(root / "home"),
        "TERM": "dumb",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "XDG_CONFIG_HOME": str(root / "config"),
        "XDG_DATA_HOME": str(root / "data"),
        "XDG_STATE_HOME": str(root / "state"),
        "XDG_CACHE_HOME": str(root / "cache"),
    }


def rss_kb(pid: int):
    try:
        text = Path(f"/proc/{pid}/status").read_text()
        m = re.search(r"^VmRSS:\s+(\d+)\s+kB", text, re.M)
        return int(m.group(1)) if m else None
    except Exception:
        return None


def measure_local(onesh_bin: Path):
    server, times, slow_mode = make_mock_server()
    base_url = f"http://127.0.0.1:{server.server_port}"
    root = Path(tempfile.mkdtemp(prefix="onesh-perf-"))
    (root / "home").mkdir()
    (root / "ws").mkdir()
    write_config(root, base_url)
    env = env_for(root)
    # Warm up (first-run bundle extraction + directory creation).
    subprocess.run(
        [str(onesh_bin), "-C", str(root / "ws"), "-p", "warm up", "--json"],
        env=env,
        cwd=root / "ws",
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=60,
    )
    # 1) --version startup time.
    version_times = []
    for _ in range(20):
        t0 = time.monotonic()
        p = subprocess.run(
            [str(onesh_bin), "--version"],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        version_times.append((time.monotonic() - t0) * 1000)
        assert p.returncode == 0
    # 2) expanded-bundle startup to first API request (local mock).
    first_request_ms = []
    for i in range(10):
        with_server_count = len(times)
        t0 = time.monotonic()
        p = subprocess.Popen(
            [str(onesh_bin), "-C", str(root / "ws"), "-p", f"probe {i}", "--json"],
            env=env,
            cwd=root / "ws",
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        rc = p.wait(timeout=30)
        assert rc == 0, f"probe failed rc={rc}"
        assert len(times) == with_server_count + 1
        first_request_ms.append((times[-1] - t0) * 1000)
    # 3) waiting RSS while blocked on API response (2s server delay).
    slow_mode["enabled"] = True
    slow_mode["received"].clear()
    p = subprocess.Popen(
        [str(onesh_bin), "-C", str(root / "ws"), "-p", "rss probe", "--json"],
        env=env,
        cwd=root / "ws",
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    assert slow_mode["received"].wait(timeout=15), "server never saw request"
    samples = []
    t_wait = time.monotonic()
    while p.poll() is None and time.monotonic() - t_wait < 1.8:
        kb = rss_kb(p.pid)
        if kb is not None:
            samples.append(kb)
        time.sleep(0.05)
    p.wait(timeout=20)
    slow_mode["enabled"] = False
    server.shutdown()

    def stats(xs):
        xs_sorted = sorted(xs)
        return {
            "min_ms": round(min(xs), 2),
            "median_ms": round(statistics.median(xs), 2),
            "p90_ms": round(xs_sorted[min(len(xs_sorted) - 1, int(len(xs_sorted) * 0.9))], 2),
            "mean_ms": round(sum(xs) / len(xs), 2),
            "samples": len(xs),
        }

    result = {
        "binary": str(onesh_bin),
        "binary_size_bytes": onesh_bin.stat().st_size,
        "version_startup": stats(version_times),
        "startup_to_first_api_request_local_mock": stats(first_request_ms),
        "waiting_rss_kb": {
            "samples": len(samples),
            "median_kb": round(statistics.median(samples), 1) if samples else None,
            "max_kb": max(samples) if samples else None,
        },
        "method": "local mock HTTP server; release binary; pre-extracted bundle; startup measured from process spawn to mock receiving request",
    }
    return result


def measure_live_overhead(onesh_bin: Path, omp_bin: Path):
    if not os.environ.get("OPENCODE_API_KEY"):
        raise SystemExit("OPENCODE_API_KEY is not set")
    root = Path(tempfile.mkdtemp(prefix="onesh-overhead-"))
    (root / "home").mkdir()
    (root / "ws").mkdir()
    # Pre-extract bundle with a mock-free --version is not enough; run once with local mock.
    server, _times, _slow = make_mock_server()
    write_config(root, f"http://127.0.0.1:{server.server_port}")
    env = env_for(root)
    subprocess.run(
        [str(onesh_bin), "-C", str(root / "ws"), "-p", "warm up", "--json"],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=60,
    )
    server.shutdown()
    # Live OneSH config (no mock provider override).
    (root / "config" / "onesh" / "config.toml").write_text(
        f'model = "{OPENCODE_GO_MODEL}"\n'
    )
    env_live = dict(env)
    env_live["OPENCODE_API_KEY"] = os.environ["OPENCODE_API_KEY"]
    prompt = "Reply with exactly: OK"
    t0 = time.monotonic()
    p = subprocess.run(
        [str(onesh_bin), "-C", str(root / "ws"), "-p", prompt, "--json"],
        env=env_live,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=120,
    )
    onesh_elapsed = time.monotonic() - t0
    onesh_data = {}
    try:
        parsed = json.loads(p.stdout)
        st = parsed.get("stats", {})
        onesh_data = {
            "exit_code": p.returncode,
            "requests": st.get("requests"),
            "first_request_input_tokens": st.get("last_input_tokens"),
            "total_input_tokens": st.get("input_tokens"),
            "output_tokens": st.get("output_tokens"),
            "cost_usd": st.get("estimated_cost_usd"),
            "elapsed_sec": round(onesh_elapsed, 3),
            "final_answer": parsed.get("final_answer"),
        }
    except Exception:
        onesh_data = {
            "exit_code": p.returncode,
            "parse_error": True,
            "stderr_preview": p.stderr[-500:],
        }
    # OMP isolated.
    omp_home = root / "omp-home"
    omp_agent = root / "omp-agent"
    omp_home.mkdir()
    omp_agent.mkdir()
    omp_env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(omp_home),
        "TERM": "dumb",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PI_CODING_AGENT_DIR": str(omp_agent),
        "OPENCODE_API_KEY": os.environ["OPENCODE_API_KEY"],
    }
    t0 = time.monotonic()
    op = subprocess.run(
        [
            str(omp_bin),
            "-p",
            "--model",
            OPENCODE_GO_MODEL,
            "--auto-approve",
            "--mode",
            "json",
            prompt,
        ],
        cwd=root / "ws",
        env=omp_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=120,
    )
    omp_elapsed = time.monotonic() - t0
    seen = set()
    usage_sum = {"input": 0, "cacheRead": 0, "output": 0, "cost": 0.0, "requests": 0}
    first = None
    for line in op.stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except Exception:
            continue
        msg = ev.get("message") if isinstance(ev.get("message"), dict) else None
        if ev.get("type") == "message_end" and msg and msg.get("role") == "assistant":
            rid = msg.get("responseId") or msg.get("timestamp")
            if rid in seen:
                continue
            seen.add(rid)
            u = msg.get("usage") or {}
            if (u.get("totalTokens") or 0) > 0:
                usage_sum["requests"] += 1
                usage_sum["input"] += int(u.get("input") or 0)
                usage_sum["cacheRead"] += int(u.get("cacheRead") or 0)
                usage_sum["output"] += int(u.get("output") or 0)
                cost = u.get("cost") or {}
                usage_sum["cost"] += float(cost.get("total") or 0.0)
                if first is None:
                    first = int(u.get("input") or 0) + int(u.get("cacheRead") or 0)
    omp_data = {
        "exit_code": op.returncode,
        "requests": usage_sum["requests"],
        "first_request_input_tokens": first,
        "total_input_tokens": usage_sum["input"] + usage_sum["cacheRead"],
        "miss_input_tokens": usage_sum["input"],
        "cache_hit_tokens": usage_sum["cacheRead"],
        "output_tokens": usage_sum["output"],
        "cost_usd": round(usage_sum["cost"], 8),
        "elapsed_sec": round(omp_elapsed, 3),
    }
    return {
        "prompt": prompt,
        "model": OPENCODE_GO_MODEL,
        "onesh": onesh_data,
        "omp": omp_data,
        "note": "first_request_input_tokens is provider-reported prompt tokens for the single trivial request (includes provider chat-template overhead); lower is better.",
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--onesh-bin", default=str(REPO / "target" / "release" / "onesh"))
    ap.add_argument("--omp-bin", default=shutil.which("omp") or "omp")
    ap.add_argument("--live", action="store_true")
    ap.add_argument("--out", default=str(REPO / "eval" / "results" / "perf.json"))
    args = ap.parse_args()
    result = {
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "local": measure_local(Path(args.onesh_bin)),
    }
    if args.live:
        result["fixed_overhead_live"] = measure_live_overhead(
            Path(args.onesh_bin), Path(args.omp_bin)
        )
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, indent=2))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
