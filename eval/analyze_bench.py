#!/usr/bin/env python3
"""Analyze a comparison JSON (base or hard suite) and emit per-task tables and
failure diagnostics."""
import json
import statistics
import sys
from pathlib import Path


def fmt(v, nd=2):
    if v is None:
        return "—"
    if isinstance(v, float):
        return f"{v:.{nd}f}"
    return str(v)


def main():
    path = Path(sys.argv[1] if len(sys.argv) > 1 else "eval/results/hard_comparison.json")
    data = json.loads(path.read_text())
    results = data["results"]
    tasks = sorted({(r["task"], r["category"]) for r in results})
    systems = sorted({r["system"] for r in results})
    print(f"# Analysis: {path} ({data.get('model')}, {data.get('runs_per_task')} runs/task)\n")
    print("## Per-task\n")
    header = "| Task | Cat | " + " | ".join(f"{s} ok/cost/miss/req/t" for s in systems) + " |"
    print(header)
    print("|---|---|" + "|".join("---:" for _ in systems) + "|")
    for task, cat in tasks:
        cells = []
        for s in systems:
            rs = [r for r in results if r["task"] == task and r["system"] == s]
            if not rs:
                cells.append("—")
                continue
            ok = sum(1 for r in rs if r["success"])
            cost = sum((r.get("cost_usd") or 0) for r in rs) / len(rs)
            miss = statistics.mean([(r.get("miss_input_tokens") or 0) for r in rs])
            req = statistics.mean([r.get("requests") or 0 for r in rs])
            tm = statistics.mean([r.get("elapsed_sec") or 0 for r in rs])
            extra = ""
            if s == "onesh":
                comp = sum(r.get("diag_compactions", 0) or 0 for r in rs)
                if comp:
                    extra = f"/c{comp}"
            cells.append(f"{ok}/{len(rs)} ${cost:.4f} {miss:.0f} {req:.1f} {tm:.0f}s{extra}")
        print(f"| {task} | {cat} | " + " | ".join(cells) + " |")

    print("\n## Failures\n")
    any_fail = False
    for r in results:
        if r["success"]:
            continue
        any_fail = True
        log = None
        try:
            log = json.loads(Path(r["log_path"]).read_text())
        except Exception:
            pass
        print(f"- **{r['task']} trial={r['trial']} {r['system']}** exit={r.get('exit_code')} check={r.get('check_exit')} timed_out={r.get('timed_out')}")
        if log:
            cerr = (log.get("check_stderr") or "").strip()
            cout = (log.get("check_stdout") or "").strip()
            fa = (log.get("metrics") or {}).get("final_answer")
            stderr = (log.get("stderr") or "").strip()
            if cerr:
                print(f"  - check_stderr: `{cerr[-400:].replace(chr(10), ' | ')}`")
            if cout:
                print(f"  - check_stdout: `{cout[-200:].replace(chr(10), ' | ')}`")
            if fa:
                print(f"  - final_answer: `{str(fa)[-300:].replace(chr(10), ' | ')}`")
            if r.get("timed_out") and stderr:
                print(f"  - stderr_tail: `{stderr[-300:].replace(chr(10), ' | ')}`")
    if not any_fail:
        print("(none)")

    print("\n## Operational diagnostics\n")
    for s in systems:
        rs = [r for r in results if r["system"] == s]
        succ = [r for r in rs if r["success"]]
        print(f"### {s}: {len(succ)}/{len(rs)} success")
        for key in ["requests", "tool_calls", "elapsed_sec"]:
            vals = [r.get(key) or 0 for r in rs]
            print(f"- {key}: mean={statistics.mean(vals):.2f} median={statistics.median(vals):.2f}")
        if s == "onesh":
            print("- used_instructions_cli:", sum(1 for r in rs if r.get("used_instructions_cli")), "/", len(rs))
            print("- used_agent_cli:", sum(1 for r in rs if r.get("used_agent_cli")), "/", len(rs))
            print("- total compactions:", sum(r.get("diag_compactions", 0) or 0 for r in rs))
            print("- shell_state_lost events:", sum(r.get("diag_shell_state_lost", 0) or 0 for r in rs))
        # failure task/trial lists
        fails = [(r["task"], r["trial"]) for r in rs if not r["success"]]
        if fails:
            print("- failures:", fails)
        # success/failure ratio by category
        cats = sorted({r["category"] for r in rs})
        for c in cats:
            sub = [r for r in rs if r["category"] == c]
            miss = sum((r.get("miss_input_tokens") or 0) for r in sub)
            cost = sum((r.get("cost_usd") or 0) for r in sub)
            hit = sum((r.get("cache_hit_tokens") or 0) for r in sub)
            ok = sum(1 for r in sub if r["success"])
            print(f"  - {c}: {ok}/{len(sub)} miss={miss} hit_rate={(hit/(hit+miss) if hit+miss else None)} cost=${cost:.6f}")


if __name__ == "__main__":
    main()
