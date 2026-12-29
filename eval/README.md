# OneSH v0.1 Evaluation

This directory contains the reproducible v0.1 evaluation harness and measured
results. External API evaluation uses only the official OpenCode Go endpoint
(`https://opencode.ai/inference/go/openai/v1`) with the existing
`OPENCODE_API_KEY` environment variable; the key is never printed or stored.
All evaluated systems run the same model (`opencode-go/deepseek-v4.1-flash`) and
endpoint.

## Files

- `run_eval.py` — 20 deterministic tasks (5 categories × 4), alternating order,
  isolated workspaces/state, resumable JSON output, and a `--self-test` that
  validates that every task check fails initially where intended and passes for
  the bundled reference solution.
- `measure_perf.py` — local startup and waiting-RSS measurements (local mock
  HTTP server, no paid calls) and `--live` fixed-overhead probe (two tiny real
  requests, one per system).
- `hard_tasks.py` — 12 harder deterministic tasks (6 categories), with
  `--self-test` validating initial failure/reference solution.
- `run_hard.py` — hard-suite runner reusing `run_eval.py` primitives; saves
  OneSH session JSONL logs and diagnostics (compactions, shell state loss,
  Goal/judge/check calls).
- `analyze_bench.py` — per-task/category analysis and diagnostics report for
  `comparison.json` / `hard_comparison.json`.
- `polyglot_tasks.py` — open-source Aider Polyglot Python adapter (8 core +
  4 harder exercises, pinned external repo commit, test restoration, reference
  self-test).
- `run_oss_bench.py` — multi-harness runner (OneSH, OMP, Pi, Pi-Freehand,
  mini-swe-agent) with isolated state, usage/cost normalization, and
  incremental JSON output.
- `run_pi_terminal_bench.py` — Docker-free Terminal-Bench-style runner using
  pinned `latent-variable/pi-terminal-bench` task JSONs; restores verifier test
  files, requires workspace change + exit 0 + verifier exit 0, supports `--self-test`,
  per-task locking, session/trajectory logs, and optional `--include-extra`.
- `analyze_oss.py` — aggregate/per-task summary and A/B comparison tables for
  OSS benchmark result files.
- `experiment_reasoning.py` — OneSH-only ablation for `send_reasoning_content`
  (edits the explicit `send_reasoning_content` config line).
- `experiment_thinking.py` — loopback proxy experiment forwarding only to the
  official OpenCode Go endpoint while injecting one request field (e.g.
  `thinking={"type":"disabled"}`); never logs the key or request bodies.
- `results/` — measured outputs:
  - `p0_live_100.json` — P0 real API: 100 consecutive `bash` tool calls
  - `live_cli_smoke.json`, `live_cli_goal.json` — live OneSH CLI smoke/Goal runs
  - `perf.json`, `overhead_breakdown.json` — latency/RSS/overhead measurements
  - `overhead_breakdown_v02.json` — direct prompt-token measurements for the
    Freehand-inspired prompt/tool update
  - `overhead_breakdown_v03.json` — prompt/tool overhead for the final
    concise prompt (estimated System+Bash 194 tokens, derived from measured
    first-request tokens; target <=200)
  - `comparison.json/.md`, `eval_run.log`, `logs/` — 20-task comparison (3 runs
    per condition)
  - `hard_comparison.json`, `hard_analysis.md`, `hard_run.log`, `hard_logs/` —
    12-task hard comparison (2 runs per condition; corrected
    `hard_refactor_signature` rerun merged; initial false-negative log kept)
  - `experiment_reasoning.json`, `experiment_reasoning_logs/` — OneSH-only
    `send_reasoning_content=false` ablation (12 runs, single trial)
  - `experiment_thinking_disabled.json`, `experiment_thinking_logs/` —
    OneSH-only `thinking=disabled` proxy ablation (12 runs, single trial)
  - `reasoning_probe.json` — direct single-request reasoning parameter probe
  - `oss_polyglot_baseline.json/.md`, `oss_polyglot_logs/` — first 5-harness
    8-task snapshot (OneSH before the iteration; OMP/Pi/Pi-Freehand/mini-swe)
  - `oss_polyglot_final_onesh.json`, `oss_polyglot_final_comparison.json/.md`
    — final OneSH single-trial run and merged 5-harness comparison
  - `oss_polyglot_ab_baseline.json/.md`, `oss_polyglot_ab_improved.json/.md`
    — OneSH 3-trial A/B (old vs prompt+meter+timeout_s; corrected
    `send_reasoning_content=true`)
  - `oss_polyglot_hard.json/.md`, `oss_polyglot_hard_logs/` — 4-task harder
    extension across all five harnesses
  - `pi_terminal_bench_baseline.json/.log/.md`, `pi_terminal_bench_baseline_logs/`
    — initial 8-task baseline before this iteration's prompt/provider/output
    changes
  - `pi_terminal_bench_final.json/.md/.log`, `pi_terminal_bench_final_logs/` —
    final 8-task × 2-trial × 5-harness measured comparison (80 runs)
  - `pi_terminal_bench_extended_1trial.json/.md` — exploratory 12-task
    (8 main + 4 extra) × 1-trial check; earlier iteration, all 12/12

## Tasks (20)

| Category | Task IDs |
|---|---|
| Exploration | `exp_count`, `exp_config`, `exp_todo_lines`, `exp_pyfiles` |
| Multi-file editing | `edit_rename`, `edit_add_tests`, `edit_versions`, `edit_upper_flag` |
| Bug fixing | `bug_offbyone`, `bug_split_once`, `bug_shell_greet`, `bug_csv_quotes` |
| Parallel investigation | `par_summary_services`, `par_audit_modules`, `par_region_totals`, `par_fix_three` |
| Long Goal | `goal_pipeline`, `goal_docs_module`, `goal_fix_median`, `goal_three_stage` |

Every task has a deterministic shell check executed after the agent process
exits. Successful completion requires both exit code 0 and check exit 0.
Task setup is written fresh per run (no cross-run workspace state).

## Hard tasks (12)

| Category | Tasks |
|---|---|
| Exploration (2) | `hard_search_many_files`, `hard_trace_chain` |
| Multi-file editing (1) | `hard_refactor_signature` |
| Spec implementation (2) | `hard_duration_spec`, `hard_interval_merge` |
| Bug fixing (3) | `hard_lru_bug`, `hard_query_bug`, `hard_shell_checks` |
| Parallel investigation (2) | `hard_parallel_five_bugs`, `hard_research_synthesis` |
| Long Goal (2) | `hard_goal_taskstore`, `hard_goal_project_fix` |

Run: `python3 eval/run_hard.py --self-test` then
`python3 eval/run_hard.py --runs 2 --out eval/results/hard_comparison.json --logs eval/results/hard_logs`;
analyze with `python3 eval/analyze_bench.py eval/results/hard_comparison.json > eval/results/hard_analysis.md`.

## Protocol

```bash
python3 eval/run_eval.py --self-test
python3 eval/run_eval.py --runs 3 --out eval/results/comparison.json
python3 eval/measure_perf.py --live --out eval/results/perf.json
python3 eval/run_pi_terminal_bench.py --self-test
```

- Per task/trial, the two systems run in alternating order
  (`(task_index + trial) % 2`); each run gets a fresh workspace, HOME, XDG
  dirs, and session/state directory.
- OneSH runs `target/release/onesh -C <ws> -p <prompt> --json`; for long-Goal
  tasks it runs `--goal GOAL.md --check <check> --judge inherit --json`.
- OMP runs `omp -p --model opencode-go/deepseek-v4.1-flash --auto-approve
  --mode json --max-cost 0.50 <prompt>` with `PI_CODING_AGENT_DIR` and `HOME`
  isolated per run. OMP's `--goal` is interactive-only in OMP 19.8.15, so Goal
  tasks give OMP the same GOAL content as a prompt and validate with the same
  external check. This asymmetry is noted in the results.
- Evaluation config for OneSH sets `goal.max_resumes = 3`,
  `goal.stagnation_limit = 3` (budget safety; production defaults 10/3) and
  `models.refresh_hours = 24` with an explicit context-limit override for the
  same model (`1,000,000` context, pricing from the bundled snapshot:
  input $0.15/M, output $0.60/M, cache read $0.003/M). It also explicitly sets
  `[providers.opencode-go] send_reasoning_content = true` to mirror the
  catalog's interleaved reasoning metadata (the model-override shortcut skips
  catalog lookup; historical standard/hard runs predate this explicit setting).
  The current config also explicitly sets `thinking = true`,
  `reasoning_effort = "high"`, and `max_tokens = 384000` (same request shape as
  Pi/Freehand; OpenCode Go reasoning models default to these when catalog
  metadata is loaded). Final OneSH prompt is concise/minimal-loop with batching
  and stopping after provided tests; successful bash results are raw
  stdout/stderr plus the `[m]` meter (exit code only on failure).
- Timeout: 180s per standard run, 300s per hard run, 300s per OSS run. Wall
  time includes process startup and all API calls.
- Usage normalization:
  - OneSH `input_tokens` is provider `prompt_tokens` (cache hit + miss),
    `cache_hit_tokens`/`cache_miss_tokens` are provider-reported; Goal runs add
    judge-call usage from the JSONL log.
  - OMP JSON streams report `usage.input` excluding cache reads; normalized
    `miss_input_tokens = usage.input`, `cache_hit_tokens = usage.cacheRead`,
    `prompt_tokens_total = input + cacheRead`; cost is summed from
    `usage.cost.total`. Usage is taken from unique assistant `message_end`
    events (responseId deduplicated).
  - Pi usage is normalized from `message_end` assistant events (`input` =
    uncached input, `cacheRead` = hit, `output` = completion); Pi-Freehand uses
    the same parser. Mini-swe usage comes from trajectory
    `messages[].extra.response.usage` (prompt/completion/cached tokens).
  - OSS costs are computed uniformly from normalized miss/hit/output tokens at
    the pinned prices; OMP/OneSH costs use the same formula for comparability.
  - Unreported cache statistics are recorded as `cache_reported=false` and
    never treated as zero. Both systems reported cache statistics on all
    OpenCode Go runs in these measurements.
- Aggregates:
  - success rate = successful runs / runs
  - miss input per success = total miss input / successes
  - cost per success = total cost / successes
  - cache hit rate = cache hit / (cache hit + miss)
  - fixed overhead measured separately (see `overhead_breakdown*.json`)
  - latency-constrained success = successful runs with elapsed <= 30s / runs

## Results summary (standard 20 tasks, measured)

Full tables: `results/comparison.md`; per-run records: `results/comparison.json`;
raw logs: `results/logs/`. 120/120 runs completed (3 runs × 20 tasks × 2 systems),
0 timeouts, CachyOS Linux x86_64 (not Debian).

| Aggregate | OneSH | OMP | OneSH/OMP |
|---|---:|---:|---:|
| Success | 60/60 (100%) | 59/60 (98.33%) | 1.017 |
| Prompt tokens total | 402,999 | 2,774,922 | 0.145 |
| Miss input tokens | 156,343 | 219,402 | 0.713 |
| Cache hit rate | 61.21% | 92.09% | 0.665 |
| Cost total (USD, estimated) | $0.056990 | $0.062045 | 0.919 |
| Miss input per success | 2,605.7 | 3,718.7 | 0.701 |
| Cost per success (USD) | $0.000950 | $0.001052 | 0.903 |
| Elapsed median / p90 (s) | 10.02 / 29.94 | 9.81 / 21.42 | 1.021 / 1.398 |

- The single OMP failure was `goal_three_stage` trial 1: its
  `src/pipeline.py` raised `ModuleNotFoundError: No module named 'src'` under
  the required `python3 src/pipeline.py` invocation (OMP used
  `python -m src.pipeline`).
- Long Goal category: OneSH 12/12 vs OMP 11/12; OneSH used more miss input and
  estimated cost there because its Goal/Judge loop makes extra calls (OMP has
  no headless Goal loop and received the goal as a prompt).
- OneSH `used_instructions_cli=true` 25/60 (all 3 `edit_rename` trials, the only
  task with an AGENTS.md probe); OneSH `used_agent_cli=true` 0/60; OMP rules
  loading is not instrumented.
- Interpretation, caveats, and unverified items are in `STATUS.md`.

## Hard-suite results summary (measured)

Full tables: `results/hard_analysis.md`; per-run records:
`results/hard_comparison.json`; logs: `results/hard_logs/`. 48/48 runs completed
(2 runs × 12 tasks × 2 systems), 0 timeouts. Raw initial score OneSH 23/24 vs
OMP 24/24; the one OneSH failure (`hard_refactor_signature` trial 1) was a
check false negative (guard test containing `hasattr(m, 'compute')`, while the
check grepped `\bcompute\b` in tests too). The check now greps only `pkg/` and
`app.py`, keeps the runtime absence guard, and the task was rerun for both
systems (2 trials each); old log retained as
`hard_refactor_signature.onesh.t1.initial_check_fail.json`.

| Aggregate | OneSH | OMP | OneSH/OMP |
|---|---:|---:|---:|
| Success | 24/24 (100%) | 24/24 (100%) | 1.000 |
| Prompt tokens total | 456,322 | 1,241,939 | 0.367 |
| Cache miss input tokens | 124,290 | 70,611 | 1.760 |
| Cache hit rate | 72.76% | 94.31% | 0.772 |
| Cost total (USD, estimated) | $0.069474 | $0.035007 | 1.985 |
| Miss input per success | 5,178.8 | 2,942.1 | 1.760 |
| Cost per success (USD) | $0.002895 | $0.001459 | 1.985 |
| Output tokens total | 83,057 | 34,835 | 2.384 |
| Elapsed median / p90 (s) | 20.30 / 48.89 | 13.63 / 24.04 | 1.490 / 2.034 |

- OneSH's extra cost is output-dominated (~84% of the cost gap); miss input is
  +$0.008052 while output is +$0.028933 (cache reads save $0.002518). OneSH
  output is 72% of its cost vs 60% for OMP.
- Long Goal is the worst category (both 4/4; OneSH $0.030441 vs OMP $0.008833);
  exploration is the only category where OneSH is cheaper ($0.002689 vs
  $0.004045).
- OneSH diagnostics: `used_instructions_cli=true` 10/24 (no hard fixture has
  AGENTS.md), `used_agent_cli=true` 1/24 (child usage not in parent metrics),
  compactions 0/24, `shell_state_lost` 1/24 (`set -e` in persistent shell caused
  bash exit during `hard_shell_checks` trial 0; task still passed after
  automatic shell recreation).
- OMP sample (`hard_duration_spec` t0 full JSON): 5 requests, 4 bash + 1 write
  tool call, one assistant message with 2 tool calls, 3,397 output tokens,
  26.3s; OneSH averaged 10 requests / 6,356 output tokens / 48.3s on that task.

### Reasoning ablations (single-trial, directional)

- Direct probe (`results/reasoning_probe.json`): default 4,791 completion
  tokens (4,320 reasoning, 31.85s); `reasoning_effort=low` 4,283; `high` 6,061;
  `thinking={"type":"disabled"}` 630 (0 reasoning, 3.76s). Single sample per
  variant; code correctness not executed in the probe.
- `send_reasoning_content=false` (`results/experiment_reasoning.json`, 12/12
  success): 75 requests, miss 56,356, output 36,707, cost $0.030833,
  elapsed 339.1s vs baseline per-12-runs ~81.5 requests, ~62,145 miss,
  ~41,529 output, ~$0.034737; per-task mixed, single trial.
- `thinking=disabled` via loopback proxy (`results/experiment_thinking_disabled.json`,
  11/12 success; proxy 92/92 upstream requests, 0 errors): 92 requests, miss
  72,151, output 34,861, cost $0.032707, elapsed 571.5s including one 300s
  timeout (`hard_duration_spec` timed out although workspace check passed).
  Not a safe blanket default; convergence worsened on some tasks.

## Open-source benchmark: Aider Polyglot (measured)

Source: `https://github.com/Aider-AI/polyglot-benchmark` pinned commit
`7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f`, cloned outside the project
(default `/tmp/harness-tools/polyglot-benchmark`; `POLYGLOT_BENCH_ROOT`
overrides). It is a curated open-source Exercism benchmark; the adapter copies
only non-hidden exercise files (never `.meta` reference solutions), restores
original `*_test.py` files before checking, and self-tests that stubs fail and
reference solutions pass (12/12). Core set (8): `grade-school`, `wordy`,
`bowling`, `tree-building`, `poker`, `forth`, `zipper`, `sgf-parsing`; harder
extension (4): `zebra-puzzle`, `go-counting`, `paasio`, `rest-api`.

External harness versions: Pi `1.12.0` (`badlogic/pi-mono` commit `d5c6ac0`),
`pi-freehand` commit `5684570` (Microsoft Freehand mode for Pi),
`mini-swe-agent` `3.1.0` (commit `eea7bc9`), OMP `19.8.15`, OneSH release
binary. Claude Code `2.1.348` and Codex CLI `0.180.0` are installed but not
runnable directly against the authorized OpenCode Go Chat Completions endpoint
(Codex requires Responses API; Claude Code requires Anthropic Messages).

Protocol: same model/endpoint/prompt/workspace, fresh HOME/XDG/state per run,
OneSH `-C <ws> -p <prompt> --json`, OMP `-p --auto-approve --mode json`,
Pi `--provider opencode-go --model deepseek-v4.1-flash --mode json -p` (and
`-e pi-freehand --freehand` for Pi-Freehand), mini-swe-agent via local run with
`openai/deepseek-v4.1-flash` at the official base URL and a per-run
`x-opencode-session` header (default mini.yaml workflow/timeouts). Costs are
computed uniformly from reported miss/hit/output tokens at the pinned prices.
OneSH's final binary includes the Freehand-inspired prompt, optional
`timeout_s`, and `[m]` status meter; its `send_reasoning_content=true` matches
the catalog default.

Core single-trial comparison (8 tasks ×1 per system; all 8/8 success):

| System | Miss in | Hit in | Hit rate | Output | Cost $ | Cost/ok $ | Req | Tools | Median / p90 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OneSH final | 38,951 | 53,504 | 57.87% | 11,201 | 0.012724 | 0.001590 | 27 | 19 | 12.24 / 18.60 |
| Pi-Freehand | 41,110 | 60,160 | 59.41% | 13,209 | 0.014272 | 0.001784 | 29 | 21 | 12.46 / 22.41 |
| Pi | 51,646 | 100,864 | 66.14% | 12,959 | 0.015825 | 0.001978 | 32 | 25 | 17.12 / 34.30 |
| OMP | 53,098 | 544,384 | 91.11% | 16,619 | 0.019569 | 0.002446 | 46 | 44 | 21.94 / 33.87 |
| mini-swe-agent | 70,649 | 176,512 | 71.42% | 37,462 | 0.033604 | 0.004201 | 40 | 42 | 38.54 / 75.08 |

OneSH A/B (8 core tasks ×3 runs each; old vs new/release binary; both with
`send_reasoning_content=true`, fresh sessions):

| Metric | Old | New | Change |
|---|---:|---:|---:|
| Success | 24/24 | 24/24 | equal |
| Miss input | 130,943 | 124,769 | -4.7% |
| Hit tokens | 243,968 | 190,592 | -21.9% |
| Hit rate | 65.07% | 60.44% | -7.1% rel. |
| Output tokens | 51,811 | 41,806 | -19.3% |
| Cost $ | 0.051460 | 0.044371 | -13.8% |
| Cost/ok $ | 0.002144 | 0.001849 | -13.8% |
| Requests / tools | 93 / 75 | 83 / 60 | -10.8% / -20.0% |
| Median / p90 s | 20.31 / 32.32 | 14.93 / 25.09 | -26.5% / -22.4% |

Hard extension (4 tasks ×1 per system; all 4/4 pass): OneSH cost $0.009244
(miss 20,030, hit 56,576, hit rate 73.85%, output 10,116), Pi-Freehand
$0.008003 (hit rate 54.41%), Pi $0.010829, OMP $0.012704 (hit rate 92.81%),
mini $0.018979; OneSH p90 latency 26.47s (OMP 104.32s). All 12 tasks passed
across harnesses, so this suite differentiates cost/token/latency and exposes
the hit-rate tradeoff, not success rate. Hit rate dropped in the OneSH A/B
because trajectories became shorter/fewer repeated prefixes; absolute miss
per success, output, cost, and latency improved. Results are single model/
endpoint; cross-harness comparison is 1 trial per task, OneSH A/B is 3 trials.

## Terminal-Bench-style local benchmark (pi-terminal-bench subset, measured)

Source: `https://github.com/latent-variable/pi-terminal-bench`, pinned commit
`3ed9d09b2fdb2d05a2af1870eb0ba135f36d031d`, MIT; task JSONs cloned outside the
project (default `/tmp/harness-tools/pi-terminal-bench/tasks`; override with
`PI_TERMINAL_BENCH_TASKS` or `--tasks-root`; fetch with
`git clone https://github.com/latent-variable/pi-terminal-bench /tmp/harness-tools/pi-terminal-bench && git -C /tmp/harness-tools/pi-terminal-bench checkout 3ed9d09b2fdb2d05a2af1870eb0ba135f36d031d`). It ports Terminal-Bench tasks
without Docker and adds hard/long-context/codegen/security/perf tasks. Fixed
8-task subset (selected before measuring):
`games-mahjong-winning-hand`, `file-operations-heterogeneous-dates`,
`hard-bash-pipeline`, `hard-concurrent-bug`, `hard-multi-file-bug`,
`long-context-api-migration`, `long-context-code-review-fix`,
`codegen-rest-api`. Four extra tasks can be enabled with `--include-extra`:
`long-context-test-generation`, `long-context-data-pipeline`,
`long-context-multi-file-config`, `codegen-state-machine`.

Protocol: same model/endpoint (`opencode-go/deepseek-v4.1-flash`), fresh
workspace/HOME/XDG per run, task prompt includes the absolute workspace path
(upstream runner format), per-task timeout 180s, verifier test files restored
from setup before checking, success requires agent exit 0 + workspace change +
verifier exit 0. Systems: OneSH release, OMP 19.8.15, Pi 1.12.0, Pi-Freehand
(`pi-freehand`), mini-swe-agent 3.1.0. Full result files:
`results/pi_terminal_bench_final.json` (+ `.md`, `.log`, `_logs/`).

Final 80-run comparison (8 tasks × 2 trials × 5 systems):

| System | Success | Miss in | Hit in | Hit rate | Output | Cost $ | Miss/ok | Cost/ok $ | Req | Tools | Median s | Mean s | p90 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OneSH | 16/16 | 61,874 | 111,104 | 64.23% | 22,249 | 0.022964 | 3,867.1 | 0.001435 | 67 | 55 | 11.36 | 12.19 | 21.80 |
| Pi | 16/16 | 89,772 | 222,720 | 71.27% | 29,410 | 0.031780 | 5,610.8 | 0.001986 | 76 | 91 | 12.32 | 17.24 | 28.24 |
| Pi-Freehand | 16/16 | 96,252 | 287,488 | 74.92% | 41,594 | 0.040257 | 6,015.8 | 0.002516 | 84 | 72 | 17.35 | 26.85 | 73.63 |
| OMP 19.8.15 | 16/16 | 88,700 | 934,400 | 91.33% | 31,835 | 0.035209 | 5,543.8 | 0.002201 | 81 | 96 | 16.31 | 21.11 | 37.73 |
| mini-swe-agent 3.1.0 | 16/16 | 144,340 | 657,920 | 82.01% | 98,053 | 0.082457 | 9,021.2 | 0.005154 | 102 | 112 | 42.85 | 47.02 | 104.92 |

- OneSH is best on cost/success, miss/success, output/success, requests, tools,
  median/mean/p90 wall time; all systems solved 16/16, so pure capability is
  tied. At a 30s/task latency SLA, OneSH is 16/16, Pi 15/16, Pi-Freehand 13/16,
  OMP 11/16, mini 4/16.
- Hit-rate caveat: OneSH's token-weighted hit rate is lower (64.23%) because
  its fixed prompt is tiny and its trajectories are shorter (4.19 req/run vs
  4.75 Pi, 5.25 Pi-Freehand). Absolute miss/success is lowest. On OneSH turns,
  median hit/previous-input is 94.9%; first and final requests account for
  16.0% and 16.8% of miss (unreusable by a later turn). OMP's 91.33% hit rate
  reflects a much larger repeated prefix (1,158,144 hit tokens become
  934,400), not lower absolute miss.
- Iteration summary: fixed prompt switched from "inspect/change/verify + report
  verified" to a concise minimal-loop prompt that explicitly stops after
  provided tests without extra stress tests; reasoning request shape matched
  to Pi (`thinking=enabled`, `reasoning_effort=high`, `max_tokens=384000`);
  bash results compacted to raw output + `[m]` meter. Initial 8-task baseline
  (1 trial): OneSH 8/8, cost $0.02266, miss 51,331, output 24,214, req 46,
  tools 41, median 16.89s, p90 72.20s. Final per-8-task-run averages: cost
  $0.01148, miss 30,937, output 11,124, req 33.5, tools 27.5, median 11.36s,
  p90 21.80s. Trial counts differ; directional only. Earlier ablations:
  `send_reasoning_content=false` reduced cost slightly but raised latency
  outliers/lowered hit rate; `temperature=0.2` caused a `codegen-rest-api`
  verifier failure (23/24) and was rejected. `laiso/ts-bench` v1 was inspected
  but not selected as the main suite (smaller TypeScript exercises requiring
  corepack setup).

## Metric limitations

- Provider billing/pricing comes from the pinned `models.dev` snapshot; costs
  are estimates based on reported tokens, not provider invoices.
- OMP Goal-task prompting differs (no headless Goal loop in OMP 19.8.15) and
  OMP may use its own multi-tool features; OneSH exposes only `bash`.
- AGENTS.md retrieval leakage is only instrumented for OneSH
  (`used_instructions_cli` in `comparison.json`, from tool-call arguments);
  OMP's automatic context/rules loading is not measured here.
- The first run of each provider/model may include cold provider cache effects;
  each run uses a fresh session ID (`x-opencode-session` for OneSH; OMP's own
  session affinity) and alternating order to reduce ordering bias.
- Hard-suite results cover only 2 trials/task and one model/endpoint; the hard
  refactor check was corrected after the initial run. Reasoning ablations are
  single-trial OneSH-only and were run without changing the release binary.
  Live compaction/resume/long-horizon behavior was not exercised (0 compactions;
  max 17 OneSH requests in a hard run). See `STATUS.md` for full caveats.
- OSS benchmark coverage: 12 Python Exercism exercises with visible tests, no
  container runtime/SWE-bench/Terminal-Bench; all harnesses solved all tasks.
  Pi/mini results use their default workflows; OneSH A/B bundles prompt,
  meter, and `timeout_s` (no individual-component causal attribution). Hit
  rate is reported alongside miss/output/cost and is not optimized by padding
  prefixes; Freehand's editable transcript is not implemented.
- pi-terminal-bench results: 8 Docker-free Terminal-Bench-style tasks × 2
  trials; all systems 16/16, so pure capability discrimination is unverified.
  The 30s SLA view provides latency-constrained separation (OneSH 16/16 vs
  Pi 15/16, OMP 11/16, Pi-Freehand 13/16, mini 4/16). Costs use the same
  pinned token prices; no cache-hit padding was used. The OneSH improvement
  bundles prompt wording, provider request parameters, and compact tool output
  (no isolated causal attribution); the target is one model/endpoint.
- Token-weighted hit rate is a short-horizon artifact here: OneSH's 64.23%
  vs OMP 91.33% comes with lower absolute miss/success (3,867 vs 5,544) and
  shorter trajectories; OneSH prefix reuse median is 94.9%. Pushing hit rate
  to 99% requires a long-horizon/many-turn benchmark or a large static prefix,
  not padding on these 4-request sessions.
- Codex and Claude Code could not use the authorized OpenCode Go Chat
  Completions endpoint without a protocol translation layer and were not run.
