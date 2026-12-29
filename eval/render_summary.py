#!/usr/bin/env python3
"""Render a Markdown summary from eval/results/comparison.json."""
import json
import sys
from pathlib import Path


def fmt(v, nd=4):
    if v is None:
        return "—"
    if isinstance(v, float):
        return f"{v:.{nd}f}"
    return str(v)


def main():
    path = Path(sys.argv[1] if len(sys.argv) > 1 else "eval/results/comparison.json")
    data = json.loads(path.read_text())
    s = data["summary"]
    lines = []
    lines.append(f"Model: `{data.get('model')}` — endpoint `{data.get('endpoint')}` — runs per task: {data.get('runs_per_task')}")
    lines.append("")
    lines.append("### Aggregate")
    lines.append("")
    lines.append("| Metric | OneSH | OMP | Ratio OneSH/OMP |")
    lines.append("|---|---:|---:|---:|")
    a = s["systems"].get("onesh", {})
    b = s["systems"].get("omp", {})

    def ratio(key):
        x, y = a.get(key), b.get(key)
        if isinstance(x, (int, float)) and isinstance(y, (int, float)) and y != 0:
            return f"{x / y:.3f}"
        return "—"

    rows = [
        ("runs", "runs"),
        ("successes", "successes"),
        ("success_rate", "success_rate"),
        ("prompt_tokens_total", "prompt_tokens_total"),
        ("miss_input_tokens", "miss_input_tokens"),
        ("cache_hit_tokens", "cache_hit_tokens"),
        ("cache_hit_rate", "cache_hit_rate"),
        ("cost_usd_total", "cost_usd_total"),
        ("miss_input_per_success", "miss_input_per_success"),
        ("cost_per_success_usd", "cost_per_success_usd"),
        ("elapsed_median_sec", "elapsed_median_sec"),
        ("elapsed_p90_sec", "elapsed_p90_sec"),
        ("timeouts", "timeouts"),
        ("check_failures", "check_failures"),
        ("process_failures", "process_failures"),
    ]
    for label, key in rows:
        lines.append(f"| {label} | {fmt(a.get(key), 6)} | {fmt(b.get(key), 6)} | {ratio(key)} |")
    lines.append("")
    lines.append("### By category")
    lines.append("")
    cats = list(s["categories"].keys())
    for cat in cats:
        lines.append(f"#### {cat}")
        lines.append("")
        lines.append("| Metric | OneSH | OMP |")
        lines.append("|---|---:|---:|")
        ca = s["categories"][cat].get("onesh", {})
        cb = s["categories"][cat].get("omp", {})
        for key in ["success_rate", "miss_input_tokens", "cache_hit_tokens", "cache_hit_rate", "cost_usd_total", "elapsed_median_sec"]:
            lines.append(f"| {key} | {fmt(ca.get(key), 6)} | {fmt(cb.get(key), 6)} |")
        lines.append("")
    # instruction usage metric for OneSH
    results = data.get("results", [])
    onesh_runs = [r for r in results if r["system"] == "onesh"]
    instruct = [r for r in onesh_runs if r.get("used_instructions_cli")]
    agent_used = [r for r in onesh_runs if r.get("used_agent_cli")]
    lines.append("### Operational notes")
    lines.append("")
    lines.append(f"- OneSH runs with `used_instructions_cli=true`: {len(instruct)}/{len(onesh_runs)}")
    lines.append(f"- OneSH runs with `used_agent_cli=true`: {len(agent_used)}/{len(onesh_runs)}")
    lines.append("- Per-run records: `eval/results/comparison.json`; raw logs: `eval/results/logs/`.")
    out = "\n".join(lines) + "\n"
    out_path = path.with_suffix(".md")
    out_path.write_text(out)
    print(out)
    print(f"Wrote {out_path}")


if __name__ == "__main__":
    main()
