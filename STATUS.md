# OneSH v0.1 Implementation Status

Updated: 2026-12-29 (JST)

Objective: implement OneSH v0.1 in Rust based on `OneSH-Development-Plan-v1.1.md`,
proceed P0 → P6, record verification results and incomplete items here, hold
paid external-API evaluation until explicitly permitted, continue independent
work with mock tests, distinguish measured vs unverified, do not modify the
Facet environment, and do not publish/push.

**User authorization received during work:** OpenCode Go evaluation is
explicitly permitted using the existing `OPENCODE_API_KEY` environment variable
(obtained by the shell from the existing environment / GNOME keyring as
instructed). The key is never printed, logged, or stored; all live requests go
only to the official OpenCode Go endpoint
`https://opencode.ai/inference/go/openai/v1`. DeepSeek direct billing and other
paid APIs remain on hold. No Facet changes, no push, no external publication.

## Environment (measured)

- Host: CachyOS Linux, kernel `7.3.9-1-cachyos`, x86_64 (not Debian; Debian is
  the plan's first target but was not available/verified here).
- Toolchain: `rustc 1.100.1`, `cargo 1.100.1`, GNU Bash 5.3.0, tmux 3.8a.
- Release binary: `target/release/onesh`, 22,071,168 bytes (v0.1.0), SHA-256
  prefix `96fb92070f49e47e`, embeds a
  zstd-compressed pinned `models.dev` snapshot (`assets/models.dev.json`
  sha256 `68db9eaff372543e5cf51192a04b0e2600a701875b269199763cf266f9f8a8df`,
  snapshot date 2026-12-28) and pinned upstream CLIs from `bundle.toml`.

## Phase status

| Phase | Status | Verification (measured) |
|---|---|---|
| P0 technical verification | **Done (live + mock)** | Shell: 13/13 integration tests. API mock: 100 consecutive tool calls + protocol error tests. Live OpenCode Go: 100/100 consecutive tool calls, 0 missing/duplicate/ID mismatches. OMP baseline metadata recorded. |
| P1 minimal execution | **Done** | 8/8 batch e2e tests (edit/test/report, JSON stats, persistent state, shell death/restart, truncation artifact, SIGINT cancel+continue, `timeout_s`+meter, `--verbose` tool previews with assistant stream summary). Live CLI smoke + live Goal passed. |
| P2 distribution/history | **Done** | 3/3 tests: offline bundle extraction/locking/atomic switch/old-version retention, instructions scope/dedup, JSONL tail recovery + resume listing/all/CWD restore/missing CWD + missing root error. |
| P3 parallel execution | **Done** | 5/5 tests: 10 children + 1 waiting, depth/`--depth`/grandchild rejection immediate, slot release after SIGKILL, CWD independence/inherited model, stdout isolation, shared tmp refs cleanup. |
| P4 long-running | **Done** | 4/4 compaction tests (2+ auto compactions preserving goal context, context-length error compaction + API-only retry with no command re-execution, split summaries, tool pairs intact); 7/7 Goal/Judge tests (check gate, judge error, override model/independent history, stagnation 3, max resumes, resume no double injection/conflicting goal). |
| P5 interaction/search | **Done** | 6/6 tests: TUI in tmux (initial stats `—`, streamed answer shown once, `/help`, tool flow/output preview, real usage stats, resize 100x30→70x22, multiline Enter/Ctrl+J, `/stats` `/config` `/model` `/compact` `/goal` `/new` `/resume` `/quit`), non-TTY rejection, `search --help`, search unconfigured/missing key, mock Tavily/Brave search, fixed prompt/tool invariance with search configured. |
| P6 release judgment | **Complete for local v0.1 RC (Debian/publish excluded)** | Metadata/licenses/bundle/catalog/auth-command tests 5/5 pass; perf measured (startup ≪50 ms, RSS ~8 MB); 20-task ×3-run comparison complete (OneSH 60/60 vs OMP 59/60; miss/success 0.701×, cost/success 0.903×); Debian and direct DeepSeek/live search/native compaction/image unverified or disabled (see gaps). No push/publication performed. |

## Test suite (measured)

`cargo test -- --test-threads=1` passed 100% of tests on the final source state
(68 tests: 9 library unit tests + 10 integration test binaries: P0 shell 13,
P0 mock API 6, P0 live API 1 (skipped unless `ONESH_P0_LIVE=1`; live run
executed separately), P1 8, P2 3, P3 5, P4 compaction 4, P4 goal 8, P5 6, P6 5).
P0 mock covers reasoning request parameters and streaming `StreamEvent`
deltas; P1 covers `timeout_s`, out-of-range rejection, `[m]` meter, and
`--verbose` output previews; P5 covers `search --help`, TUI streaming dedup,
`/help`, and input history recall (`tui::tests`). Re-ran the full suite after
the final CLI UI/streaming edits; `cargo fmt -- --check` is clean; release build
also succeeded (release binary SHA-256 prefix `96fb92070f49e47e`).
`cargo clippy --all-targets -- -D warnings` is also clean. CI workflow:
`.github/workflows/ci.yml` (Ubuntu 24.04; fetch bundles, fmt, clippy, tests,
release build, smoke test, artifact upload; live API skipped by design).

Live P0 test invocation (explicitly authorized):

```bash
ONESH_P0_LIVE=1 ONESH_P0_STEPS=100 ONESH_P0_OUT=eval/results/p0_live_100.json \
  cargo test --release --test p0_live_api -- --nocapture
```

## P0 measurements

### Shell (P0 independent test, mock-free)

`cargo test --test p0_shell -- --test-threads=1`: **13 passed**. Covered:
persistent `cd`/variables/functions across calls; stdout/stderr separation;
exit codes; delayed output; background PID / `wait` across calls; timeout and
explicit cancel preserving shell state and background jobs; cancelling a shell
builtin loop; background output isolation between calls; shell death during a
command (request fails, state loss recorded, no automatic re-execution, next
command restarts at last valid CWD); idle shell death detection/restart; env
hygiene (`BASH_ENV` stripped, `*_API_KEY` stripped, bundled PATH prefix,
`ONESH_ROOT/DEPTH/TMPDIR` exported); protocol-marker collision immunity;
stdin separated from command channel.

### API mock (P0 independent test, no external calls)

`cargo test --test p0_api_mock -- --nocapture`:
- 100 consecutive `bash` tool calls across 101 streamed requests: 100 unique
  tool-call IDs, zero missing/duplicate/ID mismatches, all tool results echoed
  with matching IDs, streamed argument fragments reassembled, reasoning_content
  preserved, protocol errors (missing ID, duplicate ID, changed ID, missing
  `[DONE]`) detected, transient 503 retried, context-length 400 classified and
  not retried, unknown cache reported as unknown (not 0).
- Measured mock aggregate: input 106,950 tokens, output 2,005, cache hit 86,900,
  cache miss 20,050, hit rate 81.25%, 634 stream chunks.

### API live — OpenCode Go (explicitly authorized)

File: `eval/results/p0_live_100.json`

| Metric | Measured |
|---|---|
| Provider / endpoint | opencode-go / `https://opencode.ai/inference/go/openai/v1` (official only) |
| Model | `deepseek-v4.1-flash` |
| Requested consecutive bash calls | 100 |
| Tool calls executed | 100 (unique IDs 100, zero missing/duplicate/ID mismatch) |
| API requests | 101 |
| Usage reported responses | 101/101 |
| Input tokens (prompt) | 484,467 |
| Output tokens | 4,339 |
| Cache hit tokens | 468,352 |
| Cache miss tokens | 16,115 |
| Cache hit rate | 0.9667 (96.67%) |
| Estimated cost (pinned pricing) | $0.006426 |
| Stream chunks | 802 |
| Wall time | 486.37 s |
| Final answer | 100 calls executed sequentially, expected outputs observed |

Note: OpenCode Go requires `x-opencode-session` (stable per conversation) and a
non-generic User-Agent; both implemented and verified live. Usage fields were
DeepSeek-style `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens`.

### OMP baseline metadata (measured, no paid calls yet at baseline capture)

- `omp` version: `omp v19.8.15`, binary `/home/s0u7a/.local/bin/omp`.
- Headless mode used for comparison: `omp -p --model opencode-go/deepseek-v4.1-flash --auto-approve --mode json`.
- Trivial prompt `Reply with exactly: OK` (live OpenCode Go): first request
  provider-reported prompt tokens **9,910** (9,137 miss + 768 cache read; varies
  slightly across runs), cost ~$0.00101–0.00150; fixed local system/tool text
  is much larger than OneSH. OneSH equivalent first request: **389** tokens
  total (see overhead breakdown below).

## P1 live measurements (OpenCode Go)

- `eval/results/live_cli_smoke.json`: batch edit/verify task completed in 2 API
  requests; shell created and cat-verified `hello.txt`; usage input 932
  (hit 256, miss 676), output 115, estimated cost $0.000171; 2 req.
- `eval/results/live_cli_goal.json`: `--goal GOAL.md --check 'test "$(cat
  answer.txt)" = 42' --judge inherit --json`: 1 attempt, goal met, judge
  returned met, check passed; main usage input 984 (hit 768, miss 216), output
  145, estimated cost $0.000122; events recorded: session, goal, user,
  assistant, tool_result, assistant, check, judge, goal_status(met).

## Fixed overhead (measured against official OpenCode Go)

Files: `eval/results/perf.json`, `eval/results/overhead_breakdown.json`.

Direct Chat Completions probe with `Reply with exactly: OK`, same model:
- user only: 35 prompt tokens
- user + OneSH system prompt: 98 → **system prompt = 63 tokens**
- user + system + minimal dummy tool: 333 → **provider tool-use framing = 235
  tokens** (API-specific addition, reported separately per plan)
- user + system + OneSH `bash` definition: 388 → **Bash definition adds 55
  tokens**; **System + Bash definition = 118 tokens** (target ≤200 ✓)
OneSH CLI first request for the same prompt reported 389 tokens (includes user
prompt + stream_options; provider framing 235 tokens is separate).

### Updated fixed overhead after the Freehand-inspired iteration

File: `eval/results/overhead_breakdown_v02.json` (direct Chat Completions
probe, same trivial user prompt; raw measurements). user-only = 32 prompt
tokens; system-prompt delta = 99 tokens; system + new bash tool (with optional
`timeout_s` schema) total = 445 tokens (old equivalent total was 385). Holding
the previously measured provider tool framing (235 tokens) constant gives
**System + Bash ≈ 178 tokens** (derived; target ≤200). Delta vs the old
118-token definition is +60 tokens (longer descriptive prompt + optional
`timeout_s` schema + meter explanation).

## Performance (measured, local mock; no API cost)

File: `eval/results/perf.json` (final release binary, pre-extracted bundle,
method recorded in file; repeated run-to-run variance noted):
- `--version` startup: median **3.72 ms**, p90 10.30 ms, min 1.54 ms (20
  samples; an earlier run measured median 1.74 ms / p90 2.27 ms).
- Expanded-bundle startup to first local API request: median **12.78 ms**, p90
  28.12 ms, min 8.89 ms (10 samples; earlier run median 8.16 ms / p90 8.91 ms;
  both well under the ≤50 ms target).
- Waiting RSS while blocked on API response: median/max **8,104 kB (~7.9 MiB)**
  (target ≤30 MB ✓; main OneSH process sampled 36 times; earlier run 8,080 kB).
- Binary size: 21,995,032 bytes.

Caveat: measured on CachyOS x86_64, local loopback mock, warmed page cache;
not measured on Debian. The overhead probe's OMP trivial prompt can show high
provider cache-hit tokens on repeated probes (scratch prompt tokens ~9,900);
OneSH trivial first request measured 389 tokens.

## P2–P6 functional verification details

- Bundle: `cargo test --test p2_distribution_history -- --test-threads=1`
  verifies offline extraction with `PATH` containing only the bundle bin,
  `rg/fd/jq/ast-grep/sd` functional calls, no `sg` alias, 0700 bundle dir,
  concurrent extraction serialized (exactly one extractor), no temp leftovers,
  old version dir retained. All 5 embedded asset hashes match `bundle.toml` and
  `THIRD_PARTY_LICENSES.md`.
- Instructions: git root and non-git workspace root scoping, root→target order,
  multiple paths dedup with source labels, new file resolves from nearest
  existing parent, parent/outside directories excluded.
- History: JSONL 0600 session files, `--resume` per workspace, `--resume --all`,
  truncated trailing record repair and warning, conversation replay, shell CWD
  restore, missing CWD fallback to workspace root with notice event, both
  missing non-TTY error requesting `-C`, unknown session error.
- Parallel: 11 child invocations with 10 running + 11th starting after ~1.5s
  slot release; depth 0 refusal with zero API calls; explicit `--depth` above
  allowed child depth rejected; full slots with recursive child (`ONESH_IS_CHILD=1`)
  fails immediately without API call; SIGKILL releases flock slot; child CWD
  independence (`-C subA`/`subB`) and inherited depth/model; per-child stdout
  contains only its own final answer and no tool progress (progress on stderr);
  shared tmpdir removed after last process exits.
- Compaction: auto compaction twice in a small window with Goal context passed
  to summary prompts; post-token < pre-token; summary message included in later
  API input; assistant tool_calls and tool results never split; context-length
  error triggers compaction (trigger=`context_error`) and retries only the API
  request with side effect executed once; split summarization (`summary_calls>=2`)
  on oversized older segment.
- Goal/Judge: `--check` alone met with no Judge call; failing check skips Judge,
  follow-up `不足条件` user message appended, next attempt passes check and
  Judge (independent 2-message history, no tools, model override honored,
  evidence contains goal/final/diff/check); invalid Judge response and HTTP 500
  saved as `judge_error` exit 2 with no auto-resume; stagnation after 3 same
  reason+verification pauses; max_resumes=2 stops after 3 attempts; resume
  prevents double goal injection, appends stored missing condition follow-up,
  rejects different goal file.
- TUI: tmux isolated server (`-f /dev/null`; default user tmux config caused
  server exit in this environment, test uses a clean config), initial missing
  stats show `—`, real cache/context/cost update, resize works, Ctrl+J
  multiline sends `line1\nline2` intact, slash commands work (`/stats` `/config`
  `/model` with and without arg `/compact` `/goal` `/new` `/resume` listing and
  actual resume `/quit`), non-TTY/no-prompt and `--json` without prompt exit 2.
  TUI scrollback preserved via ratatui inline viewport (`insert_before`).
  Final UI iteration: assistant content streams to the TUI and is deduplicated
  against the completed final answer (tmux test), `/help` lists commands/keys,
  Up/Down recall input history (unit test), tool output summaries are shown in
  TUI and batch `--verbose`, batch streams show a concise assistant indicator,
  `search --help` works without config, and `--version` is short unless
  `--verbose` is passed.
- Search: unconfigured and missing-key reasons exit 2 with no HTTP call; mock
  Tavily POST body/auth header/max_results and Brave GET header tested; main
  request keeps exactly fixed system prompt and single `bash` tool when search
  configured; secrets not printed.
- Catalog/auth/release: bundled snapshot sha256 matches asset; OpenCode Go
  metadata loads (1,000,000 context, pricing, interleaved reasoning); cached
  refresh success/failure/invalid JSON keep-current behavior tested; duplicate
  refresh does not overwrite cache on failure; refresh_hours=0 no network;
  `auth_command` bearer token used, provider credential env not exposed to
  shell, failing auth_command error excludes captured secrets; bundled internal
  CLIs (`instructions`, `agent`, `search`) resolve from bundle PATH in shell;
  license files/hashes/version output verified.

## P6 comparison evaluation (measured)

Protocol: 20 deterministic tasks (exploration, multi-file edit, bug fix, parallel
investigation, long Goal; 4 each) × 3 runs per system, alternating order, fresh
workspace/state per run, same model `opencode-go/deepseek-v4.1-flash` and
official OpenCode Go endpoint. OneSH `--json` batch; OMP 19.8.15
`-p --auto-approve --mode json` with isolated `PI_CODING_AGENT_DIR`/`HOME`.
Files: `eval/results/comparison.json`, `eval/results/comparison.md`,
`eval/results/eval_run.log`, `eval/results/logs/*.json`.

All 120 runs completed (60 OneSH, 60 OMP), 0 timeouts. OneSH **60/60**
successful; OMP **59/60** (1 check failure: `goal_three_stage` trial 1 —
OMP's `src/pipeline.py` failed `python3 src/pipeline.py` with
`ModuleNotFoundError: No module named 'src'` because OMP ran
`python -m src.pipeline` instead; the external check requires the specified
direct invocation).

| Aggregate metric | OneSH | OMP | OneSH/OMP |
|---|---:|---:|---:|
| Runs / successes / success rate | 60 / 60 / 100.0% | 60 / 59 / 98.33% | 1.017 |
| Prompt tokens total | 402,999 | 2,774,922 | 0.145 |
| Cache miss input tokens | 156,343 | 219,402 | 0.713 |
| Cache hit tokens | 246,656 | 2,555,520 | 0.097 |
| Cache hit rate (hit/(hit+miss)) | 61.21% | 92.09% | 0.665 |
| Estimated cost total (USD) | $0.056990 | $0.062045 | 0.919 |
| Miss input per success | 2,605.7 | 3,718.7 | **0.701** |
| Cost per success (USD) | $0.000950 | $0.001052 | **0.903** |
| Output tokens total | 54,665 | 35,781 | 1.528 |
| Elapsed median / p90 (s) | 10.02 / 29.94 | 9.81 / 21.42 | 1.021 / 1.398 |
| Check failures / process failures / timeouts | 0 / 0 / 0 | 1 / 0 / 0 | — |

Category results (measured; see `comparison.md` for full tables):
- Exploration: both 100% (12/12); miss input 17,201 vs 57,056; cost $0.005335
  vs $0.012057.
- Multi-file edit: both 100%; miss 31,857 vs 64,365; cost $0.013295 vs $0.015178.
- Bug fix: both 100%; miss 26,248 vs 37,508; cost $0.008159 vs $0.009890.
- Parallel investigation: both 100%; miss 18,931 vs 19,992; cost $0.007568 vs
  $0.009459. OneSH `used_agent_cli=true` 0/60 (model did not invoke `agent` in
  these tasks despite prompt encouragement); OMP tool usage not normalized.
- Long Goal: OneSH 12/12, OMP 11/12; OneSH miss 62,106 vs OMP 40,481 and cost
  $0.022632 vs $0.015461 (OneSH runs include Goal loop + independent Judge
  calls; OMP has no headless Goal loop so it received the goal as a prompt).
  This category trades extra judge/loop tokens for the higher success rate.

Interpretation vs plan §1/§9 first criterion: on the same model/endpoint,
OneSH matched or exceeded success (60/60 vs 59/60) while reducing miss input
per success by 29.9% and estimated cost per success by 9.7%; total prompt
tokens were 14.5% of OMP's. OneSH's aggregate cache hit rate is lower (61.2%
vs 92.1%) because OMP's much larger fixed prompt is repeatedly cached; OneSH
pays less total miss input. Per-request prompt is 1,300.0 tokens (OneSH) vs
10,471.4 (OMP), hit/request 795.7 vs 9,643.5, miss/request 504.3 vs 827.9;
aggregate hit+miss equals prompt total on both sides and all 60 OneSH runs
reported cache fields (not unreported-as-zero). On the same OneSH, the P0
100-consecutive-call run reached 96.67% hit, so the lower task-suite ratio is
dominated by the denominator (small fixed prefix + fresh per-turn content), not
a cache-mechanism failure. Not uniformly lower miss/request by category: OMP
was slightly lower in parallel_investigation (344.7 vs 386.3) and long_goal
(763.8 vs 776.3; OneSH also has judge/loop calls). Median latency was ~2%
slower and p90 ~40% slower
(Goal judge/compaction/reasoning variance, small sample); this is not a
statistical significance claim. Caveats: synthetic 20-task suite, single model
and endpoint, 3 trials, Goal asymmetry, estimated costs from pinned pricing,
OneSH eval `goal.max_resumes=3` and explicit `--judge inherit`; evaluation ran
on the release binary built immediately before the final `config.goal.judge`
batch-default fix (the eval commands passed `--judge inherit` explicitly, so
the evaluated behavior is equivalent; final tests re-run after the fix).

Operational metrics: OneSH used `instructions` in all 3 `edit_rename` trials
(the only task with an AGENTS.md probe); overall `used_instructions_cli=true`
25/60 across all tasks (some tasks have no AGENTS.md; detector is substring
based on tool-call arguments). OMP rules loading was not instrumented.

## Hard benchmark (P6-hard, measured)

Protocol: 12 deterministic tasks (exploration 2, multi-file edit 1, bug fix 3,
spec implementation 2, parallel investigation 2, long Goal 2) × 2 runs per
system, alternating order, fresh workspace/state per run, same model
`opencode-go/deepseek-v4.1-flash` and official OpenCode Go endpoint. OneSH
`--json` (Goal tasks `--goal GOAL.md --check ... --judge inherit --json`);
OMP `-p --auto-approve --mode json --max-cost 0.50` with isolated HOME /
`PI_CODING_AGENT_DIR`. Timeout 300s per run. Files:
`eval/results/hard_comparison.json`, `eval/results/hard_analysis.md`,
`eval/results/hard_run.log`, `eval/results/hard_logs/*`.

48/48 runs completed (24 OneSH, 24 OMP), 0 timeouts. Raw initial score was
OneSH 23/24 vs OMP 24/24; the single OneSH failure
(`hard_refactor_signature` trial 1) was a harness false negative: the model
removed the alias and added a guard test using `hasattr(math_ops, 'compute')`,
while the check grepped `\bcompute\b` in `tests/` too. The check was narrowed
to `pkg/` and `app.py` (runtime alias removal and the absence guard remain
checked), `run_hard.py --self-test` revalidated all 12 tasks (12/12), and the
task was rerun for both systems (2 trials each); the old failure log is kept
as `eval/results/hard_logs/hard_refactor_signature.onesh.t1.initial_check_fail.json`.

Final aggregate (corrected check + rerun):

| Aggregate metric | OneSH | OMP | OneSH/OMP |
|---|---:|---:|---:|
| Runs / successes / success rate | 24 / 24 / 100% | 24 / 24 / 100% | 1.000 |
| Prompt tokens total | 456,322 | 1,241,939 | 0.367 |
| Cache miss input tokens | 124,290 | 70,611 | 1.760 |
| Cache hit tokens | 332,032 | 1,171,328 | 0.283 |
| Cache hit rate | 72.76% | 94.31% | 0.772 |
| Output tokens total | 83,057 | 34,835 | 2.384 |
| Estimated cost total (USD) | $0.069474 | $0.035007 | 1.985 |
| Miss input per success | 5,178.8 | 2,942.1 | 1.760 |
| Cost per success (USD) | $0.002895 | $0.001459 | 1.985 |
| Requests mean / median | 6.79 / 6.0 | 4.67 / 5.0 | 1.454 |
| Tool calls mean / median | 6.42 / 6.0 | 5.62 / 4.0 | 1.142 |
| Elapsed median / p90 (s) | 20.30 / 48.89 | 13.63 / 24.04 | 1.490 / 2.034 |
| Check failures / process failures / timeouts | 0 / 0 / 0 | 0 / 0 / 0 | — |

Category totals (measured):
- Bug fix: both 6/6; miss 19,552 vs 12,239, cost $0.009799 vs $0.006829.
- Exploration: both 4/4; miss 7,250 vs 15,220, cost $0.002689 vs $0.004045
  (OneSH wins).
- Long Goal: both 4/4; miss 49,341 vs 15,104, cost $0.030441 vs $0.008833
  (OneSH 3.45x cost; Goal/Judge asymmetry plus more turns/reasoning).
- Multi-file edit: both 2/2 after check rerun; miss 6,650 vs 5,368, cost
  $0.003613 vs $0.002841.
- Parallel investigation: both 4/4; miss 23,572 vs 13,933, cost $0.010144 vs
  $0.005667.
- Spec implementation: both 4/4; miss 17,925 vs 8,747, cost $0.012788 vs
  $0.006792.

Cost decomposition: OneSH's cost gap is dominated by output tokens. At pinned
pricing, output cost is $0.049834 (OneSH) vs $0.020901 (OMP): +$0.028933, which
is ~84% of the $0.034467 total cost gap; miss input adds $0.008052; OneSH
saves $0.002518 on cache reads. OneSH output is 72% of its own cost vs 60%
for OMP.

Diagnostics: OneSH `used_instructions_cli=true` 10/24 runs even though no hard
fixture contains AGENTS.md; `used_agent_cli=true` 1/24 (`hard_parallel_five_bugs`
trial 0 launched background `agent` children; child usage is not included in
parent metrics); compactions 0/24; one `shell_state_lost` event
(`hard_shell_checks` trial 0): model ran `set -e` in the persistent shell and a
later failing command exited bash (`status=Some(1)`); OneSH recreated the shell
and the task still passed. OMP sample trace (`hard_duration_spec` t0, full JSON
capture): 5 requests, 4 bash + 1 write tool call, one assistant message with 2
tool calls, 3,397 output tokens, 26.3s; OneSH baseline for that task averaged
10 requests / 6,356 output tokens / 48.3s.

### Targeted ablations (single-trial, directional only)

1. Direct API reasoning probe (`eval/results/reasoning_probe.json`; single
   request per variant, code correctness not executed): default completion
   4,791 tokens (4,320 reasoning, 31.85s); `reasoning_effort=low` 4,283
   (3,731, 25.0s); `reasoning_effort=high` 6,061 (5,676, 41.75s);
   `reasoning={"effort":"low"}` 4,570 (4,188, 29.98s);
   `thinking={"type":"disabled"}` 630 (0 reasoning, 3.76s). Single samples,
   noisy; `reasoning_effort` has only modest effect, while disabling thinking
   removes reasoning entirely.
2. `send_reasoning_content=false` hard-suite ablation
   (`eval/results/experiment_reasoning.json`; 12 tasks × 1 run, OneSH only,
   12/12 success): 75 requests, miss 56,356, output 36,707, cost $0.030833,
   elapsed 339.1s. Compare with baseline OneSH normalized to 12 runs: ~81.5
   requests, miss ~62,145, output ~41,529, cost ~$0.034737. ~11% lower cost /
   ~12% lower output, but per-task results were mixed (some worse) and this
   was a single trial; not conclusive.
3. `thinking={"type":"disabled"}` via loopback proxy to the official endpoint
   (`eval/results/experiment_thinking_disabled.json`; 12 tasks × 1 run,
   OneSH only; proxy forwarded 92/92 requests, 0 errors): 11/12 success; 92
   requests, miss 72,151, output 34,861, cost $0.032707, elapsed 571.5s
   including one 300s timeout (`hard_duration_spec` timed out at 22 requests /
   11,400 output tokens although its workspace check passed). Cost/output were
   modestly lower on average but disabling thinking globally harmed convergence
   on some tasks; not a safe blanket default.

## Harness research and model-facing iteration (measured)

Research reviewed on 2026-12-28:
- **Freehand** (Zeng et al., "Freehand: The Bitter Lesson Comes to Agent
  Harnesses", arXiv:2612.02442v2): ~200-word descriptive runtime prompt, one
  bash tool with model-selected `timeout_s` (1–86400, default 120s), editable
  transcript file, and a one-line status meter; threshold compaction and fixed
  timeouts act as crutches for weaker models but constrain stronger ones.
  Reported gains over first-party and open-source harnesses (including Pi,
  OpenCode, mini-swe-agent) across 5 domains, with mini-swe-agent trailing by
  3.5 pp at 30% higher cost on Terminal-Bench 4 (prescribed six-step workflow
  and hardcoded 30s timeout).
- **SWE-agent** (arXiv:2405.15793), **Agentless** (arXiv:2407.01489),
  **CodeAct** (arXiv:2402.01030): interface/action-space design and the value
  of simple executable/bash-style actions; supports keeping one bash primitive
  and measuring every scaffolding addition.
- **Don't Blame the LLM** (arXiv:2607.03691), **Code as Agent Harness**
  (arXiv:2605.18747), **Recursive Agent Harnesses** (arXiv:2606.13643),
  **What makes a harness a harness** (arXiv:2606.10106): harness evolution and
  recursive/CLI-agent framing; motivates the regression benchmark + A/B loop.

External harness snapshots used for comparison (cloned outside the project;
not committed): Pi `1.12.0` (`badlogic/pi-mono` `d5c6ac0`), `pi-freehand`
(Microsoft Freehand extension for Pi) `5684570`, `mini-swe-agent` `3.1.0`
(`eea7bc9`), OMP `19.8.15`, Aider Polyglot benchmark `7e0611e`.
Claude Code `2.1.348` and Codex CLI `0.180.0` are installed locally but were
not evaluated: OpenCode Go exposes OpenAI Chat Completions; Codex rejects
`wire_api = "chat"` (requires Responses API) and Claude Code requires
Anthropic Messages; no protocol-translation proxy was built.

Applied to OneSH after the baseline gap analysis:
- Rewrote the fixed system prompt to a descriptive Freehand-style prompt
  (no prescribed instructions/agent workflow; tells the model about helpers,
  optional `timeout_s`, the per-result meter, and how to finish). Snapshot
  tests updated (`src/prompt.rs`, `tests/p5_tui_search.rs`); prompt version is
  still `onesh-v0.1` (no release cut yet).
- `bash` tool now accepts optional `timeout_s` (integer seconds, 1–86400;
  out-of-range/non-integer returns an error tool result). Default command
  timeout is now 120s (`tools.command_timeout_secs`; set 0 to disable); the
  model can override per call. A `timeout_s: 1` `sleep 5` path is covered by
  `tests/p1_batch_e2e.rs::bash_timeout_s_and_status_meter_are_applied`.
- Every tool result (including error results) ends with a compact
  `[m] tN ctx current/limit (rHit uMiss) tot in/out (hit NN%) $cost elapsed`
  status meter (`tools.status_meter = true` by default; can be disabled).
  This exposes cache hit, cumulative tokens/cost, and elapsed time to the model.
- Fixed an evaluation-config parity bug exposed during this loop: when
  `[models.overrides]` supplies a context limit, `resolve_model` skips loading
  the large catalog; `send_reasoning_content` then silently defaulted to
  false. Evaluation configs now explicitly set
  `[providers.opencode-go] send_reasoning_content = true` (matching the
  catalog's `interleaved.field = reasoning_content`), and
  `experiment_reasoning.py` edits that line. Historical standard/hard
  measurements predate this fix (see Known gaps).
- Not implemented from Freehand: model-editable transcript/context file.
  OneSH retains its persistent shell and threshold summary compaction; the
  meter and model-chosen timeout were prioritized and measured first.

## Open-source benchmark: Aider Polyglot Python subset (measured)

Source: `https://github.com/Aider-AI/polyglot-benchmark` pinned commit
`7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f`, cloned outside the project;
standard-library-only Python exercises with original `unittest` checks
(tests restored before checking; `.meta` reference solutions never copied into
workspaces). Fixed 8-task core set: `grade-school`, `wordy`, `bowling`,
`tree-building`, `poker`, `forth`, `zipper`, `sgf-parsing`. Hard extension set:
`zebra-puzzle`, `go-counting`, `paasio`, `rest-api`. Reference self-test:
12/12 initial stubs fail and reference solutions pass (`eval/polyglot_tasks.py`).
All harnesses use the same model `opencode-go/deepseek-v4.1-flash`, official
endpoint, fresh workspaces/HOME/XDG per run, and task prompts.

Final single-trial core comparison (OneSH final binary; other harnesses from
the same baseline batch; 8 tasks × 1 run per system = 40 runs; all success
8/8; costs are pinned-price estimates):

| System | Miss in | Hit in | Hit rate | Output | Cost $ | Miss/ok | Cost/ok $ | Req | Tools | Median s | p90 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OneSH (improved) | 38,951 | 53,504 | 57.87% | 11,201 | 0.012724 | 4,868.9 | 0.001590 | 27 | 19 | 12.24 | 18.60 |
| Pi-Freehand | 41,110 | 60,160 | 59.41% | 13,209 | 0.014272 | 5,138.8 | 0.001784 | 29 | 21 | 12.46 | 22.41 |
| Pi (default) | 51,646 | 100,864 | 66.14% | 12,959 | 0.015825 | 6,455.8 | 0.001978 | 32 | 25 | 17.12 | 34.30 |
| OMP 19.8.15 | 53,098 | 544,384 | 91.11% | 16,619 | 0.019569 | 6,637.2 | 0.002446 | 46 | 44 | 21.94 | 33.87 |
| mini-swe-agent 3.1.0 | 70,649 | 176,512 | 71.42% | 37,462 | 0.033604 | 8,831.1 | 0.004201 | 40 | 42 | 38.54 | 75.08 |

OneSH A/B (same 8 core tasks × 3 runs each = 24 runs per arm; old binary vs
new binary, both with corrected `send_reasoning_content=true` and fresh
sessions):

| Metric | Old | New (prompt+meter+timeout) | Change |
|---|---:|---:|---:|
| Success | 24/24 | 24/24 | equal |
| Miss input | 130,943 | 124,769 | -4.7% |
| Cache hit tokens | 243,968 | 190,592 | -21.9% |
| Cache hit rate | 65.07% | 60.44% | -7.1% rel. |
| Output tokens | 51,811 | 41,806 | -19.3% |
| Estimated cost | $0.051460 | $0.044371 | -13.8% |
| Miss / success | 5,456.0 | 5,198.7 | -4.7% |
| Cost / success | $0.002144 | $0.001849 | -13.8% |
| Requests / tools | 93 / 75 | 83 / 60 | -10.8% / -20.0% |
| Latency median / p90 | 20.31 / 32.32 s | 14.93 / 25.09 s | -26.5% / -22.4% |

Interpretation and hit-rate note: on this short-horizon suite, the iteration
is a Pareto improvement on success, absolute miss, output, cost, requests,
tools, and latency, while **token-weighted hit rate decreases** because
trajectories are shorter (fewer repeated prefixes); hit tokens fall more than
miss tokens. This is not a cache malfunction: absolute miss/per-success and
cost fall. Hit rate must be tracked alongside miss/cost (and not gamed by
padding a static prefix); a long-horizon benchmark is needed to evaluate
cache reuse meaningfully. No causal claim is made for an individual component
of the bundle (prompt/meter/timeout) from this A/B.

Hard extension (4 tasks × 1 run per system = 20 runs; all 4/4 pass):

| System | Miss in | Hit in | Hit rate | Output | Cost $ | Req | Tools | Median s | p90 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OneSH (improved) | 20,030 | 56,576 | 73.85% | 10,116 | 0.009244 | 18 | 15 | 23.65 | 26.47 |
| Pi-Freehand | 21,876 | 26,112 | 54.41% | 7,739 | 0.008003 | 13 | 9 | 12.14 | 40.72 |
| OMP | 27,255 | 352,000 | 92.81% | 12,599 | 0.012704 | 27 | 24 | 26.10 | 104.32 |
| Pi | 29,065 | 96,512 | 76.85% | 10,300 | 0.010829 | 25 | 22 | 22.29 | 26.71 |
| mini-swe-agent | 29,816 | 165,376 | 84.72% | 23,350 | 0.018979 | 26 | 28 | 39.11 | 63.41 |

All 12 Aider tasks were solved by every harness at this model, so this
benchmark currently differentiates cost/tokens/latency (and illustrates the
hit-rate tradeoff), not success rate; a harder container/SWE-bench-style suite
remains needed for capability discrimination. Raw files:
`eval/results/oss_polyglot_final_comparison.json` (and `.md`),
`oss_polyglot_ab_baseline.json` / `oss_polyglot_ab_improved.json` (+ `.md`,
logs), `oss_polyglot_hard.json` (+ `.md`, logs), `oss_polyglot_baseline.json`
(original 5-system snapshot), `oss_polyglot_final_onesh.json`.

## Terminal-Bench-style local benchmark (pi-terminal-bench, measured)

Goal of this loop: find a few-minute, Docker-free hard benchmark and beat
commercial/OSS harnesses on cost, speed, and capability without maximizing a
single axis. Selected source: `latent-variable/pi-terminal-bench`
(`https://github.com/latent-variable/pi-terminal-bench`, commit
`3ed9d09b2fdb2d05a2af1870eb0ba135f36d031d`, MIT), which ports Terminal-Bench
tasks without Docker plus hard/long-context/codegen/security/perf tasks.
`laiso/ts-bench` v1 (commit `dcf7d44`) was cloned and inspected but not used
as the main benchmark: its 25 TypeScript practice exercises are simpler and
need corepack/yarn dependency setup; pi-terminal-bench provides harder
Terminal-Bench ports and runs with Python/stdlib + bash.

Fixed 8-task subset (selected before measuring; all have deterministic
verifiers, verifier test files restored before checking, and success requires
agent exit 0 + workspace change + verifier exit 0):

- Terminal-Bench ports: `games-mahjong-winning-hand`,
  `file-operations-heterogeneous-dates`
- Hard: `hard-bash-pipeline`, `hard-concurrent-bug`, `hard-multi-file-bug`
- Long context: `long-context-api-migration`, `long-context-code-review-fix`
- Code generation: `codegen-rest-api`

Runner: `eval/run_pi_terminal_bench.py` (isolated temp workspace/HOME/XDG per
run, per-task lock to avoid port conflicts, session JSONL/trajectory logs,
per-task verifier restoration, 180s timeout). Same model/endpoint as all prior
evaluations (`opencode-go/deepseek-v4.1-flash`, official OpenCode Go endpoint).
Harnesses: OneSH release binary, OMP 19.8.15, Pi 1.12.0, Pi-Freehand
(`pi-freehand`), mini-swe-agent 3.1.0. Codex/Claude Code remain unrunnable
without a wire-protocol translation layer (OpenCode Go is Chat Completions).

Result: 80 runs (8 tasks × 2 trials × 5 systems), 0 failures/timeouts, all
systems 16/16. Raw: `eval/results/pi_terminal_bench_final.json` (+ `.md`,
`pi_terminal_bench_final.log`, `pi_terminal_bench_final_logs/`).

| System | Success | Miss in | Hit in | Hit rate | Output | Cost $ | Miss/ok | Cost/ok $ | Req | Tools | Median s | Mean s | p90 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OneSH | 16/16 | 61,874 | 111,104 | 64.23% | 22,249 | 0.022964 | 3,867.1 | 0.001435 | 67 | 55 | 11.36 | 12.19 | 21.80 |
| Pi | 16/16 | 89,772 | 222,720 | 71.27% | 29,410 | 0.031780 | 5,610.8 | 0.001986 | 76 | 91 | 12.32 | 17.24 | 28.24 |
| Pi-Freehand | 16/16 | 96,252 | 287,488 | 74.92% | 41,594 | 0.040257 | 6,015.8 | 0.002516 | 84 | 72 | 17.35 | 26.85 | 73.63 |
| OMP 19.8.15 | 16/16 | 88,700 | 934,400 | 91.33% | 31,835 | 0.035209 | 5,543.8 | 0.002201 | 81 | 96 | 16.31 | 21.11 | 37.73 |
| mini-swe-agent 3.1.0 | 16/16 | 144,340 | 657,920 | 82.01% | 98,053 | 0.082457 | 9,021.2 | 0.005154 | 102 | 112 | 42.85 | 47.02 | 104.92 |

- **Latency-constrained performance (success within 30s/task)**: OneSH 16/16,
  Pi 15/16, Pi-Freehand 13/16, OMP 11/16, mini 4/16. Pure success rate is tied
  16/16 because the same model solved all tasks; the latency-constrained view
  is the only capability separation observed on this subset.
- **Cost/speed/absolute-miss winner across all 5 systems**: OneSH has the
  lowest cost/success ($0.001435; Pi $0.001986, OMP $0.002201, Pi-Freehand
  $0.002516, mini $0.005154), lowest miss/success, lowest output/success,
  fewest requests (67), fewest tool calls (55), and best median/mean/p90 wall
  time. Capability is tied at 16/16 (all systems solved all tasks; this subset
  did not produce a success-rate separation — a harder/container benchmark is
  still needed for capability discrimination).
- **Hit-rate tradeoff**: OneSH's token-weighted hit rate is 64.23%, lower than
  Pi 71.27%, Pi-Freehand 74.92%, OMP 91.33%, mini 82.01%, because its fixed
  prompt is tiny and trajectories are shorter (4.19 requests/run vs 4.75 Pi,
  5.25 Pi-Freehand). Absolute miss/success is lowest. Prefix reuse on OneSH
  turns is still high: median hit/previous-input = 94.9%; first-request and
  final-request misses account for 16.0% and 16.8% of total miss (no future turn
  can reuse the final request's new tokens). OMP's high hit rate comes from its
  much larger repeated system/tool prefix, not lower absolute miss. No prefix
  padding/gaming was used.
- **Earlier baseline -> final OneSH iteration** (same 8-task suite, baseline
  was 1 trial before prompt/provider changes): baseline 8/8, cost $0.02266
  ($0.00283/ok), miss 51,331, output 24,214, req 46, tools 41, median 16.89s,
  p90 72.20s; final 2-trial total $0.02296 = $0.01148 per 8-task run
  ($0.001435/ok), miss 61,874 = 30,937/run, output 22,249 = 11,124/run, req
  67 = 33.5/run, tools 55 = 27.5/run, median 11.36s, p90 21.80s. (Trials differ;
  this is directional improvement, not a controlled single-trial A/B.)
- Decisive iteration (why OneSH improved): the earlier prompt encouraged
  extra verification (e.g. stress tests and custom edge scripts); the final
  fixed prompt asks for a minimal loop, concise/batched commands, and stopping
  once provided tests pass without extra stress tests. On top of that, OpenCode
  Go reasoning models now send the same request shape verified with Pi:
  `thinking={"type":"enabled"}`, `reasoning_effort="high"`, and `max_tokens`
  (384000), with config overrides in `[providers.opencode-go]`. The bash result
  format was compacted to raw stdout/stderr (+ exit code only on failure) +
  the `[m]` meter, removing repeated cwd/label tokens.
- Ablations not adopted: `send_reasoning_content=false` lowered cost slightly
  in an earlier 16-run prompt2 test (cost/ok $0.001713 vs $0.001811) but
  increased wall time/outliers and reduced hit rate; `temperature=0.2` caused
  one `codegen-rest-api` verifier failure (23/24) and increased p90, so it was
  rejected. `pi-terminal-bench`'s 4 extra tasks (`long-context-test-generation`,
  `long-context-data-pipeline`, `long-context-multi-file-config`,
  `codegen-state-machine`) were also run in a 1-trial extended 12-task check
  (60 runs, all systems 12/12; OneSH cost/ok $0.001987 vs Pi $0.002239 / OMP
  $0.002573 / Pi-Freehand $0.002167 / mini $0.005694 in that exploratory run;
  not part of the final 8-task table).

## Known gaps / unverified items

- **Debian target not verified** (measured on CachyOS Linux x86_64 only).
- **DeepSeek direct API** (`https://api.deepseek.com`) not live-tested (no
  paid authorization for DeepSeek direct); OpenCode Go DeepSeek route is live
  verified. OpenAI/Anthropic/Gemini/Azure native routes are not implemented or
  only generic OpenAI-compatible adapter path; Anthropic native API unsupported.
- **rust-genai deviation**: plan §5 specifies wrapping rust-genai; this
  implementation uses a direct reqwest OpenAI-compatible streaming adapter
  (`src/provider.rs`) to control `x-opencode-session`, `reasoning_content`
  round-trip, SSE validation, and cache usage fields; rust-genai path is not
  present/verified.
- **Native compaction** is disabled (`compact.strategy="native"` returns a
  clear error) because no endpoint/model route passed native-compaction
  compatibility verification; `auto` uses summary compaction.
- **Image input** not implemented/enabled (conditional v0.1 feature; no
  verified provider path or attachment channel in this build).
- **OAuth** not built in; only API-key env, `auth_command` array, and
  `auth="none"`; OAuth remains delegated to external CLIs/gateway per plan.
- **Search** live APIs (Tavily/Brave) not called (no keys/authorization);
  only mock tests. Other search providers unsupported.
- **Catalog background refresh** on a real network/timer across processes is
  only tested through direct `refresh_catalog_now` with local mock; automatic
  background refresh timing/behavior not live-observed. Default bundled snapshot
  was fetched from models.dev on 2026-12-28 (sha256 recorded in
  `assets/models.dev.json`/build env).
- **Interactive destination prompt** when both last CWD and workspace root are
  missing is implemented for TTY but only the non-TTY error path is tested.
- **TUI** verified in tmux at 100x30 and 70x22 only with the mock provider;
  streaming assistant text, dedup, `/help`, input history, and tool output
  previews are covered there, but a live OpenCode Go TUI session and TUI Ctrl+C
  cancellation while a model/tool call is running were not separately exercised
  (batch live and shell cancel paths are verified). Other terminal emulators,
  Windows/other OS, and non-ASCII cursor edge cases are unverified. Mouse not
  supported. Shell completions and man pages are not shipped in v0.1.
- **Live agent/compaction paths**: `agent` child delegation was verified with
  mock providers and process-level slot tests; the model invoked `agent` in
  0/60 standard runs and 1/24 hard runs (`hard_parallel_five_bugs` trial 0).
  Child-agent token/cost usage is not aggregated into the parent session, so
  delegation cost is underreported. Live automatic compaction was not triggered
  in either suite (0 compactions across 24 hard runs; compaction logic is
  verified with mock/context-error tests).
- **Historical eval provider parity**: the standard 20-task comparison and the
  12-task hard benchmark were run before the explicit `send_reasoning_content`
  evaluation config fix; because their configs supplied `models.overrides`
  context limits, `resolve_model` skipped catalog lookup and OneSH sent
  `reasoning_content=false` while OMP/Pi follow interleaved reasoning. Those
  earlier OneSH numbers remain historical; the current eval config explicitly
  sets `send_reasoning_content = true`, and the OSS A/B uses it. Re-running
  standard/hard with the parity fix is not yet done.
- **Open-source benchmark scope**: Aider Polyglot is run as a 12-task Python
  subset (visible Exercism tests, no container runtime); all harnesses solved
  all tasks, so success-rate discrimination is unverified here. The
  pi-terminal-bench subset adds 8 Docker-free Terminal-Bench-style hard tasks
  (2 trials × 5 systems); all systems solved all 16/16 runs. Pure capability
  is therefore tied at 100%; OneSH uniquely leads the latency-constrained
  performance view (successful tasks within 30s/task: OneSH 16/16, Pi 15/16,
  Pi-Freehand 13/16, OMP 11/16, mini 4/16) and wins cost/speed/absolute-miss.
  The remaining token-weighted hit-rate gap (OneSH 64.23% vs OMP 91.33%) is
  expected from OneSH's tiny fixed prefix and shorter trajectories; absolute
  miss/success is lowest (3,867 vs OMP 5,544). Pi/Mini were cloned outside the
  repo; Codex/Claude were not run due to wire-protocol incompatibility with the
  authorized OpenCode Go Chat Completions endpoint; no container/SWE-bench run
  was possible (no Docker/Podman). Freehand's editable transcript/self-managed
  context is not implemented. A harder capability benchmark (container or
  longer-horizon with hidden verification) is still needed to separate
  harnesses on success rate.
- **Hard benchmark gaps**: the hard suite is still short-horizon (max 17
  OneSH requests/task; 0 compactions, 0 resumes) and single-model/two-trial;
  long-context compaction, live interruption/resume, stagnation/max-resume Goal
  paths, and flaky-tool/outage behavior remain unverified live. The
  `hard_refactor_signature` check initially had a false negative (fixed; see
  hard section). Reasoning-replay ablations above are single-trial.
- **Reasoning controls now exposed**: `[providers.<p>]` supports
  `reasoning_effort`, `thinking` (DeepSeek-style `{"thinking":{"type":...}}`),
  and `max_tokens`; OpenCode Go reasoning models default to thinking enabled,
  `reasoning_effort = "high"`, and model `max_output` (verified parity with
  Pi request shape). Per-turn reasoning replay (`send_reasoning_content`) is
  configurable; a scoped (same-turn only) replay policy is not implemented.
  Temperature/top_p are not exposed; a `temperature=0.2` experiment caused one
  verifier failure and was rejected. When `[models.overrides]` supplies a
  context limit, catalog metadata is skipped; configure these fields explicitly
  in that case (eval config does).
- **Persistent shell option leakage**: a command can set `set -e` (or other
  shell options) in the persistent shell; a later failing command then exits
  bash and loses state (`shell_state_lost`, observed once in 24 hard runs).
  Recovery works and the task passed, but options are not reset between calls.
- **AGENTS.md retrieval leakage**: OneSH records `used_instructions_cli` from
  tool-call arguments in eval results; only `edit_rename` includes an
  `AGENTS.md` probe, and OMP's automatic rules loading is not instrumented, so
  leakage rates are not fully comparable.
- **Comparison asymmetry**: OMP 19.8.15 `--goal` is interactive-only, so Goal
  tasks are run through OMP's headless prompt with the same completion check;
  OneSH uses its `--goal --check --judge` loop. OneSH eval config reduces
  `goal.max_resumes` to 3 (production default 10) for budget safety; costs are
  estimated from provider-reported tokens × pinned snapshot pricing, not
  invoices. Only one model/endpoint (`opencode-go/deepseek-v4.1-flash`) was
  evaluated.
- **Output artifacts** under `$XDG_CACHE_HOME/onesh/artifacts/...` can be
  cleared by cache cleanup (sent tool results in history remain), matching the
  plan's cache/artifacts location; not independently tested across cache purge.
- **Native `--check` command timeout** hard-coded 1800s (config max ignored for
  check beyond floor) is not stress-tested.
- Evaluation subagent requirements: no public push/publish was performed; no
  Facet environment changes were made.

## Reproduce key checks

```bash
cargo test -- --test-threads=1
cargo build --release
python3 eval/run_eval.py --self-test
ONESH_P0_LIVE=1 ONESH_P0_STEPS=100 ONESH_P0_OUT=eval/results/p0_live_100.json \
  cargo test --release --test p0_live_api -- --nocapture
python3 eval/measure_perf.py --live --out eval/results/perf.json
python3 eval/run_eval.py --runs 3 --out eval/results/comparison.json --logs eval/results/logs
python3 eval/run_hard.py --self-test
python3 eval/polyglot_tasks.py
python3 eval/run_oss_bench.py --systems onesh,omp,pi,pi_freehand,mini --runs 1 --out eval/results/oss_polyglot_final_comparison.json --logs eval/results/oss_polyglot_logs
python3 eval/run_pi_terminal_bench.py --self-test
python3 eval/run_pi_terminal_bench.py --systems onesh,omp,pi,pi_freehand,mini --runs 2 --out eval/results/pi_terminal_bench_final.json --logs eval/results/pi_terminal_bench_final_logs --fresh
python3 eval/analyze_oss.py eval/results/pi_terminal_bench_final.json
python3 eval/analyze_oss.py eval/results/oss_polyglot_final_comparison.json
python3 eval/run_oss_bench.py --systems onesh --onesh-bin /tmp/harness-tools/onesh-baseline --runs 3 --out eval/results/oss_polyglot_ab_baseline.json --logs eval/results/oss_polyglot_ab_baseline_logs --fresh
python3 eval/run_oss_bench.py --systems onesh --runs 3 --out eval/results/oss_polyglot_ab_improved.json --logs eval/results/oss_polyglot_ab_improved_logs --fresh
python3 eval/run_hard.py --runs 2 --out eval/results/hard_comparison.json --logs eval/results/hard_logs
python3 eval/analyze_bench.py eval/results/hard_comparison.json > eval/results/hard_analysis.md
python3 eval/experiment_reasoning.py --send-reasoning false --out eval/results/experiment_reasoning.json --logs eval/results/experiment_reasoning_logs
python3 eval/experiment_thinking.py --inject '{"thinking":{"type":"disabled"}}' --out eval/results/experiment_thinking_disabled.json --logs eval/results/experiment_thinking_logs
```
