#!/usr/bin/env python3
"""Cross-harness evaluation on the open-source Aider Polyglot Python subset.

All harnesses use the same model/endpoint (OpenCode Go,
opencode-go/deepseek-v4.1-flash) and receive the same task prompt/workspace.
Each run gets a fresh workspace, HOME/XDG dirs and session state.
"""
import argparse
import json
import math
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run_eval as base
import polyglot_tasks as poly

REPO = base.REPO
MODEL = "opencode-go/deepseek-v4.1-flash"
API_ENDPOINT = "https://opencode.ai/inference/go/openai/v1"
INPUT_COST, OUTPUT_COST, CACHE_READ_COST = 0.15, 0.60, 0.003  # USD/M tokens

DEFAULT_PI_BIN = "/tmp/harness-tools/pi-env/node_modules/.bin/pi"
DEFAULT_PI_FREEHAND = "/tmp/harness-tools/pi-freehand"
DEFAULT_MINI_BIN = "/tmp/harness-tools/mswe-venv/bin/mini"
DEFAULT_MINI_CONFIG = "/tmp/harness-tools/mini-swe-agent/src/minisweagent/config/mini.yaml"
DEFAULT_SYSTEMS = ["onesh", "omp", "pi", "pi_freehand", "mini"]


def uniform_cost(miss, hit, out):
    return round((miss * INPUT_COST + hit * CACHE_READ_COST + out * OUTPUT_COST) / 1e6, 8)


def base4_env(extra=None):
    env = {
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "TERM": "dumb",
        "OPENCODE_API_KEY": os.environ["OPENCODE_API_KEY"],
    }
    if extra:
        env.update(extra)
    return env


def trunc(text, n=200000):
    text = text or ""
    return text if len(text) <= n else text[:n] + f"\n...[truncated {len(text)-n} chars]"


def parse_pi_events(stdout, elapsed):
    seen = set()
    req = tool_calls = miss = hit = out = 0
    final_text = None
    for line in stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except Exception:
            continue
        etype = ev.get("type")
        if etype and "tool" in str(etype) and ("start" in str(etype) or etype == "tool_call"):
            tool_calls += 1
        msg = ev.get("message")
        if etype == "message_end" and isinstance(msg, dict) and msg.get("role") == "assistant":
            rid = msg.get("responseId") or msg.get("timestamp") or json.dumps(msg.get("usage"), sort_keys=True)
            if rid in seen:
                continue
            seen.add(rid)
            u = msg.get("usage") or {}
            if isinstance(u, dict) and (u.get("totalTokens") or u.get("input") or u.get("output")):
                req += 1
                # Pi normalizes usage.input to uncached input; cacheRead is cached input.
                miss += int(u.get("input") or 0)
                hit += int(u.get("cacheRead") or 0) + int(u.get("cacheWrite") or 0) * 0  # cacheWrite is not a hit
                out += int(u.get("output") or 0)
            for item in msg.get("content") or []:
                if isinstance(item, dict) and item.get("type") == "text" and item.get("text"):
                    final_text = item.get("text")
    return {
        "requests": req, "tool_calls": tool_calls,
        "miss_input_tokens": miss, "cache_hit_tokens": hit,
        "prompt_tokens_total": miss + hit, "output_tokens": out,
        "cost_usd": uniform_cost(miss, hit, out), "final_answer": final_text,
    }


def run_pi(args, task, ws, run_root, trial, freehand=False):
    home = run_root / "home"
    agent_dir = run_root / "pi-agent"
    home.mkdir(parents=True, exist_ok=True)
    agent_dir.mkdir(parents=True, exist_ok=True)
    env = base4_env({"HOME": str(home), "PI_CODING_AGENT_DIR": str(agent_dir),
                     "XDG_CONFIG_HOME": str(run_root / "config"),
                     "XDG_DATA_HOME": str(run_root / "data"),
                     "XDG_STATE_HOME": str(run_root / "state"),
                     "XDG_CACHE_HOME": str(run_root / "cache")})
    cmd = [str(args.pi_bin), "--provider", "opencode-go", "--model", "deepseek-v4.1-flash",
           "--mode", "json", "-p", task["prompt"]]
    if freehand:
        cmd[1:1] = ["-e", str(args.pi_freehand), "--freehand"]
    t0 = time.monotonic()
    timed_out = False
    try:
        p = subprocess.run(cmd, cwd=ws, env=env, capture_output=True, text=True, timeout=args.timeout)
        exit_code, stdout, stderr = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        timed_out = True
        exit_code = 124
        stdout = e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or "")
        stderr = e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
    elapsed = time.monotonic() - t0
    m = parse_pi_events(stdout, elapsed)
    m.update({"exit_code": exit_code, "timed_out": timed_out, "elapsed_sec": round(elapsed, 3),
              "usage_reported": bool(m["requests"]), "cache_reported": True, "stdout": stdout, "stderr": stderr})
    return m


def parse_mini_trajectory(traj_path):
    if not Path(traj_path).exists():
        return None
    try:
        d = json.loads(Path(traj_path).read_text())
    except Exception:
        return None
    req = tool_calls = miss = hit = out = 0
    final_text = None
    for m in d.get("messages", []):
        if m.get("role") != "assistant":
            continue
        ex = m.get("extra") or {}
        resp = ex.get("response") if isinstance(ex.get("response"), dict) else {}
        u = resp.get("usage") if isinstance(resp.get("usage"), dict) else None
        if u:
            req += 1
            prompt = int(u.get("prompt_tokens") or 0)
            details = u.get("prompt_tokens_details") or {}
            cached = details.get("cached_tokens")
            if cached is None:
                cached = u.get("prompt_cache_hit_tokens")
            if cached is None:
                cached = ((u.get("opencode") or {}).get("tokens") or {}).get("cache_read")
            cached = int(cached or 0)
            # Some OpenAI-compatible responses put total prompt tokens in prompt_tokens.
            miss_b = max(0, prompt - cached)
            hit_b = cached
            if miss_b == 0 and prompt > 0 and cached >= prompt:
                hit_b = prompt
            miss += miss_b
            hit += hit_b
            out += int(u.get("completion_tokens") or 0)
        tcs = m.get("tool_calls") or []
        tool_calls += len(tcs)
        content = m.get("content")
        if isinstance(content, str) and content.strip():
            final_text = content
    info = d.get("info") or {}
    stats = info.get("model_stats") if isinstance(info.get("model_stats"), dict) else {}
    return {
        "requests": req, "tool_calls": tool_calls,
        "miss_input_tokens": miss, "cache_hit_tokens": hit,
        "prompt_tokens_total": miss + hit, "output_tokens": out,
        "cost_usd": uniform_cost(miss, hit, out), "final_answer": final_text,
        "api_calls_reported": stats.get("api_calls"),
    }


def run_mini(args, task, ws, run_root, trial):
    home = run_root / "home"
    home.mkdir(parents=True, exist_ok=True)
    cfg = run_root / "mini-overlay.yaml"
    traj = run_root / "mini_traj.json"
    session = f"onesh-oss-mini-{task['slug']}-{trial}-{uuid.uuid4().hex[:8]}"
    cfg.write_text(f'''model:
  model_name: openai/deepseek-v4.1-flash
  context_window: 1000000
  cost_tracking: ignore_errors
  model_timeout: 180
  model_kwargs:
    custom_llm_provider: openai
    api_base: {API_ENDPOINT}
    extra_headers:
      x-opencode-session: {session}
agent:
  mode: yolo
  step_limit: 40
  cost_limit: 0
''')
    env = base4_env({"HOME": str(home), "MSWEA_CONFIGURED": "true", "MSWEA_SILENT_STARTUP": "1",
                     "MSWEA_GLOBAL_CONFIG_DIR": str(run_root / "mini-global"),
                     "XDG_CONFIG_HOME": str(run_root / "config"),
                     "OPENAI_API_KEY": os.environ["OPENCODE_API_KEY"],
                     "LITELLM_LOCAL_MODEL_COST_MAP": "True"})
    cmd = [str(args.mini_bin), "-c", str(args.mini_config), "-c", str(cfg),
           "-t", task["prompt"], "-y", "--exit-immediately", "-o", str(traj)]
    t0 = time.monotonic()
    timed_out = False
    try:
        p = subprocess.run(cmd, cwd=ws, env=env, capture_output=True, text=True, timeout=args.timeout)
        exit_code, stdout, stderr = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        timed_out = True
        exit_code = 124
        stdout = e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or "")
        stderr = e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
    elapsed = time.monotonic() - t0
    m = parse_mini_trajectory(traj)
    traj_text = Path(traj).read_text() if Path(traj).exists() else ""
    if m is None:
        m = {"requests": 0, "tool_calls": 0, "miss_input_tokens": 0, "cache_hit_tokens": 0,
             "prompt_tokens_total": 0, "output_tokens": 0, "cost_usd": 0.0, "final_answer": None}
    m.update({"exit_code": exit_code, "timed_out": timed_out, "elapsed_sec": round(elapsed, 3),
              "usage_reported": bool(m["requests"]), "cache_reported": True,
              "stdout": stdout, "stderr": stderr, "trajectory": traj_text})
    return m


def run_onesh(args, task, ws, run_root, trial):
    out_dir = run_root / "onesh"
    cfg_dir = out_dir / "config"
    base.write_onesh_config(cfg_dir)
    provider_lines = getattr(args, "onesh_provider_lines", "")
    if provider_lines:
        cfg_path = cfg_dir / "onesh" / "config.toml"
        text = cfg_path.read_text()
        marker = "[providers.opencode-go]\n"
        extra = provider_lines.strip("\n").splitlines()
        if marker in text:
            start = text.index(marker) + len(marker)
            nxt = text.find("\n[", start)
            end = len(text) if nxt == -1 else nxt + 1
            section = text[start:end]
            for line in extra:
                key = line.split("=", 1)[0].strip()
                import re as _re
                pat = _re.compile(rf"^\s*{_re.escape(key)}\s*=.*$", _re.M)
                if pat.search(section):
                    section = pat.sub(line, section, count=1)
                else:
                    section = section.rstrip("\n") + "\n" + line + "\n"
            text = text[:start] + section + text[end:]
        else:
            text += "\n[providers.opencode-go]\n" + provider_lines.strip("\n") + "\n"
        cfg_path.write_text(text)
    if args.onesh_extra_config:
        with open(cfg_dir / "onesh" / "config.toml", "a") as f:
            f.write("\n" + args.onesh_extra_config + "\n")
    for d in [out_dir / "home", out_dir / "state", out_dir / "cache", out_dir / "data"]:
        d.mkdir(parents=True, exist_ok=True)
    env = base4_env({"HOME": str(out_dir / "home"),
                     "XDG_CONFIG_HOME": str(cfg_dir),
                     "XDG_STATE_HOME": str(out_dir / "state"),
                     "XDG_CACHE_HOME": str(out_dir / "cache"),
                     "XDG_DATA_HOME": str(out_dir / "data")})
    cmd = [str(args.onesh_bin), "-C", str(ws), "-p", task["prompt"], "--json"]
    t0 = time.monotonic()
    timed_out = False
    try:
        p = subprocess.run(cmd, cwd=ws, env=env, capture_output=True, text=True, timeout=args.timeout)
        exit_code, stdout, stderr = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        timed_out = True
        exit_code = 124
        stdout = e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or "")
        stderr = e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
    elapsed = time.monotonic() - t0
    parsed = None
    try:
        parsed = json.loads(stdout.strip())
    except Exception:
        pass
    events = []
    sess_files = sorted((out_dir / "state").rglob("*.jsonl")) if (out_dir / "state").is_dir() else []
    session_text = ""
    if sess_files:
        try:
            session_text = sess_files[-1].read_text()
            events = [json.loads(l) for l in session_text.splitlines() if l.strip()]
        except Exception:
            pass
    m = base.normalize_onesh(parsed, events, exit_code, timed_out, elapsed)
    hit = m.get("cache_hit_tokens") or 0
    miss = m.get("miss_input_tokens") or 0
    out = m.get("output_tokens") or 0
    m["cost_usd"] = uniform_cost(miss, hit, out)
    m.update({"stdout": stdout, "stderr": stderr, "session_log": session_text})
    return m


def run_omp(args, task, ws, run_root, trial):
    out_dir = run_root / "omp"
    home = out_dir / "home"
    agent_dir = out_dir / "agent"
    for d in [home, agent_dir]:
        d.mkdir(parents=True, exist_ok=True)
    env = base4_env({"HOME": str(home), "PI_CODING_AGENT_DIR": str(agent_dir)})
    cmd = [str(args.omp_bin), "-p", "--model", MODEL, "--auto-approve", "--mode", "json",
           "--max-cost", "0.50", task["prompt"]]
    t0 = time.monotonic()
    timed_out = False
    try:
        p = subprocess.run(cmd, cwd=ws, env=env, capture_output=True, text=True, timeout=args.timeout)
        exit_code, stdout, stderr = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        timed_out = True
        exit_code = 124
        stdout = e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or "")
        stderr = e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
    elapsed = time.monotonic() - t0
    m = base.normalize_omp(stdout, exit_code, timed_out, elapsed)
    hit = m.get("cache_hit_tokens") or 0
    miss = m.get("miss_input_tokens") or 0
    out = m.get("output_tokens") or 0
    m["cost_usd"] = uniform_cost(miss, hit, out)
    if m.get("output_tokens") is None:
        m["cost_usd"] = None
    m.update({"stdout": stdout, "stderr": stderr})
    return m


def summarize(results):
    systems = {}
    for sys_name in sorted({r["system"] for r in results}):
        rs = [r for r in results if r["system"] == sys_name]
        succ = [r for r in rs if r["success"]]
        n = len(rs)
        hit = sum((r.get("cache_hit_tokens") or 0) for r in rs)
        miss = sum((r.get("miss_input_tokens") or 0) for r in rs)
        out = sum((r.get("output_tokens") or 0) for r in rs)
        cost = sum((r.get("cost_usd") or 0) for r in rs)
        elapsed = [r["elapsed_sec"] for r in rs]
        systems[sys_name] = {
            "runs": n, "successes": len(succ),
            "success_rate": round(len(succ) / n, 4) if n else None,
            "miss_input_tokens": miss, "cache_hit_tokens": hit,
            "prompt_tokens_total": hit + miss, "output_tokens": out,
            "cache_hit_rate": round(hit / (hit + miss), 4) if hit + miss else None,
            "cost_usd_total": round(cost, 8),
            "miss_per_success": round(miss / len(succ), 1) if succ else None,
            "cost_per_success_usd": round(cost / len(succ), 8) if succ else None,
            "output_per_success": round(out / len(succ), 1) if succ else None,
            "requests_total": sum((r.get("requests") or 0) for r in rs),
            "tool_calls_total": sum((r.get("tool_calls") or 0) for r in rs),
            "elapsed_median_sec": round(statistics.median(elapsed), 3) if elapsed else None,
            "elapsed_p90_sec": round(sorted(elapsed)[max(0, math.ceil(0.9 * len(elapsed)) - 1)], 3) if elapsed else None,
            "timeouts": sum(1 for r in rs if r.get("timed_out")),
            "failures": [{"task": r["task"], "trial": r["trial"], "check_exit": r.get("check_exit"),
                          "exit_code": r.get("exit_code"), "timed_out": r.get("timed_out")}
                         for r in rs if not r["success"]],
        }
    return systems


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--systems", default=",".join(DEFAULT_SYSTEMS))
    ap.add_argument("--runs", type=int, default=1)
    ap.add_argument("--only", default="")
    ap.add_argument("--task-set", choices=["core", "hard"], default="core")
    ap.add_argument("--timeout", type=int, default=300)
    ap.add_argument("--out", default=str(REPO / "eval" / "results" / "oss_polyglot_baseline.json"))
    ap.add_argument("--logs", default=str(REPO / "eval" / "results" / "oss_polyglot_logs"))
    ap.add_argument("--polyglot-root", default=None)
    ap.add_argument("--fresh", action="store_true")
    ap.add_argument("--onesh-bin", default=str(REPO / "target" / "release" / "onesh"))
    ap.add_argument("--omp-bin", default=shutil.which("omp") or str(Path.home() / ".local" / "bin" / "omp"))
    ap.add_argument("--pi-bin", default=DEFAULT_PI_BIN)
    ap.add_argument("--pi-freehand", default=DEFAULT_PI_FREEHAND)
    ap.add_argument("--mini-bin", default=DEFAULT_MINI_BIN)
    ap.add_argument("--mini-config", default=DEFAULT_MINI_CONFIG)
    ap.add_argument("--onesh-extra-config", default="")
    args = ap.parse_args()
    if not os.environ.get("OPENCODE_API_KEY"):
        raise SystemExit("OPENCODE_API_KEY is not set")
    systems = [s.strip() for s in args.systems.split(",") if s.strip()]
    for s in systems:
        if s not in DEFAULT_SYSTEMS:
            raise SystemExit(f"unknown system {s}")
    task_ids = poly.TASK_IDS if args.task_set == "core" else poly.HARD_TASK_IDS
    tasks = poly.load_tasks(args.polyglot_root, task_ids)
    only = [s.strip() for s in args.only.split(",") if s.strip()]
    if only:
        tasks = [t for t in tasks if any(o in t["id"] or o in t["slug"] for o in only)]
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
            old = json.loads(out_path.read_text())
            results = old.get("results", [])
        except Exception:
            results = []
    done = {(r["task"], r["system"], r["trial"]) for r in results}
    runner = {
        "onesh": lambda t, ws, rr, tr: run_onesh(args, t, ws, rr, tr),
        "omp": lambda t, ws, rr, tr: run_omp(args, t, ws, rr, tr),
        "pi": lambda t, ws, rr, tr: run_pi(args, t, ws, rr, tr, freehand=False),
        "pi_freehand": lambda t, ws, rr, tr: run_pi(args, t, ws, rr, tr, freehand=True),
        "mini": lambda t, ws, rr, tr: run_mini(args, t, ws, rr, tr),
    }
    for trial in range(args.runs):
        for ti, task in enumerate(tasks):
            order = systems[(ti + trial) % len(systems):] + systems[:(ti + trial) % len(systems)]
            for sys_name in order:
                key = (task["id"], sys_name, trial)
                if key in done:
                    print(f"skip {task['id']} {sys_name} t{trial}", flush=True)
                    continue
                run_root = Path(tempfile.mkdtemp(prefix=f"onesh-oss-{sys_name}-{task['slug']}-"))
                try:
                    ws = run_root / "ws"
                    poly.setup_workspace(task, ws)
                    res = runner[sys_name](task, ws, run_root, trial)
                    check_code, check_out, check_err = poly.check(task, ws, timeout=120)
                    success = (check_code == 0 and res.get("exit_code") == 0 and not res.get("timed_out"))
                    rec = {
                        "task": task["id"], "slug": task["slug"], "category": task["category"],
                        "system": sys_name, "trial": trial, "success": success,
                        "check_exit": check_code, "exit_code": res.get("exit_code"),
                        "timed_out": bool(res.get("timed_out")),
                        "elapsed_sec": res.get("elapsed_sec"),
                        "requests": res.get("requests") or 0,
                        "tool_calls": res.get("tool_calls") or 0,
                        "usage_reported": bool(res.get("usage_reported")),
                        "cache_reported": bool(res.get("cache_reported")),
                        "prompt_tokens_total": res.get("prompt_tokens_total") or 0,
                        "miss_input_tokens": res.get("miss_input_tokens") or 0,
                        "cache_hit_tokens": res.get("cache_hit_tokens") or 0,
                        "output_tokens": res.get("output_tokens") or 0,
                        "cost_usd": res.get("cost_usd"),
                        "final_answer_preview": (res.get("final_answer") or "")[:500],
                    }
                    log_path = logs_dir / f"{task['id']}.{sys_name}.t{trial}.json"
                    log_obj = {
                        "metrics": rec,
                        "stdout": trunc(res.get("stdout", "")),
                        "stderr": trunc(res.get("stderr", "")),
                        "check_stdout": check_out,
                        "check_stderr": check_err,
                    }
                    for extra_key in ("session_log", "trajectory"):
                        if res.get(extra_key):
                            suffix = ".session.jsonl" if extra_key == "session_log" else ".traj.json"
                            ep = logs_dir / f"{task['id']}.{sys_name}.t{trial}{suffix}"
                            ep.write_text(trunc(res[extra_key], 2_000_000))
                            log_obj[extra_key + "_path"] = str(ep)
                    log_path.write_text(json.dumps(log_obj, indent=2))
                    rec["log_path"] = str(log_path)
                    results.append(rec)
                    done.add(key)
                    print(f"{task['id']:22s} {sys_name:12s} t{trial} {'PASS' if success else 'FAIL'} "
                          f"check={check_code} exit={res.get('exit_code')} req={rec['requests']} "
                          f"miss={rec['miss_input_tokens']} out={rec['output_tokens']} "
                          f"cost=${(rec['cost_usd'] or 0):.5f} t={rec['elapsed_sec']}s", flush=True)
                finally:
                    shutil.rmtree(run_root, ignore_errors=True)
                payload = {
                    "suite": "aider_polyglot_python_subset",
                    "source": "https://github.com/Aider-AI/polyglot-benchmark",
                    "source_commit": poly.PINNED_COMMIT,
                    "tasks": [t["id"] for t in tasks],
                    "model": MODEL, "endpoint": API_ENDPOINT,
                    "pricing_usd_per_million": {"miss_input": INPUT_COST, "output": OUTPUT_COST, "cache_read": CACHE_READ_COST},
                    "runs": len(results), "results": results,
                    "summary": summarize(results),
                }
                out_path.write_text(json.dumps(payload, indent=2))
    payload = {
        "suite": "aider_polyglot_python_subset",
        "source": "https://github.com/Aider-AI/polyglot-benchmark",
        "source_commit": poly.PINNED_COMMIT,
        "tasks": [t["id"] for t in tasks],
        "model": MODEL, "endpoint": API_ENDPOINT,
        "pricing_usd_per_million": {"miss_input": INPUT_COST, "output": OUTPUT_COST, "cache_read": CACHE_READ_COST},
        "runs": len(results), "results": results,
        "summary": summarize(results),
    }
    out_path.write_text(json.dumps(payload, indent=2))
    print(json.dumps(payload["summary"], indent=2))


if __name__ == "__main__":
    main()
