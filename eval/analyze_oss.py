#!/usr/bin/env python3
"""Summarize and compare run_oss_bench.py result JSON files."""
import argparse
import json
import statistics
from pathlib import Path


def summarize(path):
    d = json.loads(Path(path).read_text())
    return d


def table(d):
    rows = []
    for sys_name, v in sorted(d.get("summary", {}).items()):
        rows.append((sys_name, v))
    print(f"# {d.get('suite')}  runs={d.get('runs')}  model={d.get('model')}")
    print("| System | Success | Miss in | Hit in | Hit rate | Output | Cost $ | Miss/ok | Cost/ok $ | Req | Tools | Median s | p90 s |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for sys_name, v in rows:
        print(
            f"| {sys_name} | {v['successes']}/{v['runs']} | {v['miss_input_tokens']} | "
            f"{v['cache_hit_tokens']} | {v['cache_hit_rate']} | {v['output_tokens']} | "
            f"{v['cost_usd_total']:.6f} | {v['miss_per_success']} | {v['cost_per_success_usd']} | "
            f"{v['requests_total']} | {v['tool_calls_total']} | {v['elapsed_median_sec']} | {v['elapsed_p90_sec']} |"
        )
    if any(v["failures"] for v in d.get("summary", {}).values()):
        print("Failures:")
        for sys_name, v in rows:
            for f in v["failures"]:
                print(" ", sys_name, f)


def pair_compare(a_path, b_path):
    a = summarize(a_path)
    b = summarize(b_path)
    sa, sb = a["summary"], b["summary"]
    # Compare matching system names (e.g., against same system in baseline file).
    for sys_name in sorted(set(sa) & set(sb)):
        x, y = sa[sys_name], sb[sys_name]
        print(f"\n## A/B: {sys_name} ({a_path} -> {b_path})")
        keys = [
            ("successes", "runs"), ("miss_input_tokens", None), ("cache_hit_tokens", None),
            ("cache_hit_rate", None), ("output_tokens", None), ("cost_usd_total", None),
            ("requests_total", None), ("tool_calls_total", None),
            ("elapsed_median_sec", None), ("elapsed_p90_sec", None),
        ]
        for k, denom in keys:
            vx, vy = x.get(k), y.get(k)
            if vx is None or vy is None:
                continue
            if isinstance(vx, (int, float)) and isinstance(vy, (int, float)):
                if k in ("successes",):
                    print(f"- successes: {vx}/{x['runs']} -> {vy}/{y['runs']}")
                elif vx:
                    print(f"- {k}: {vx} -> {vy} ({(vy - vx) / vx * 100:+.1f}%)")
                else:
                    print(f"- {k}: {vx} -> {vy}")


def per_task(d, sys_name=None):
    from collections import defaultdict
    by = defaultdict(list)
    for r in d["results"]:
        if sys_name and r["system"] != sys_name:
            continue
        by[r["task"]].append(r)
    for task in sorted(by):
        rs = by[task]
        print(task, " | ".join(
            f"{r['system']} {'ok' if r['success'] else 'FAIL'} req={r['requests']} out={r['output_tokens']} "
            f"miss={r['miss_input_tokens']} hit={r['cache_hit_tokens']} t={r['elapsed_sec']}"
            for r in sorted(rs, key=lambda z: z["system"])
        ))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("files", nargs="+")
    ap.add_argument("--compare", action="store_true")
    ap.add_argument("--per-task", action="store_true")
    args = ap.parse_args()
    for i, p in enumerate(args.files):
        d = summarize(p)
        table(d)
        if args.per_task:
            per_task(d)
        if args.compare and i + 1 < len(args.files):
            pair_compare(p, args.files[i + 1])


if __name__ == "__main__":
    main()
