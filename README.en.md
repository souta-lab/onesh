<p align="center">
  <img src="assets/icon-256.png" width="128" height="128" alt="OneSH icon">
</p>

# OneSH

[![CI](https://github.com/souta-lab/onesh/actions/workflows/ci.yml/badge.svg)](https://github.com/souta-lab/onesh/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Everything is a CLI. One tool. Static prompt. Append-only context.**

English | [日本語](README.md)

OneSH is a minimal open-source coding agent written in Rust. It gives the model
exactly one tool — a persistent Bash shell — and lets Unix CLIs and child
`onesh` processes handle editing, searching, parallel work, verification, and
long-running goals.

The model-visible system prompt and `bash` tool definition are fixed per
release. Dynamic state (date, cwd, git status, model name, child depth) is never
injected into them, and earlier conversation content is never rewritten. That
keeps the request prefix stable for provider prompt caching.

> Status: v0.1.0, Linux x86_64 verified. See [STATUS.md](STATUS.md) for measured
> verification, known gaps, and the exact state of every subsystem.

## Why OneSH?

- **One tool, nothing hidden.** The model gets `bash(command, timeout_s?)`.
  Editing, searching, batch work, tests, and delegation are ordinary commands.
  There is no tool-selection schema to drift or fixed workflow to fight.
- **A tiny fixed contract.** The prompt and tool definition are deterministic
  per release: no injected date, cwd, repo state, or child metadata.
- **Append-only conversation.** History is an immutable JSONL append log.
  Previous messages are never rewritten, so the provider can reuse cached
  prefixes.
- **Everything is a CLI.** `onesh` ships with `instructions`, `agent`, and
  `search` as regular command-line programs. The same commands are available to
  the model and to scripts.
- **Real harness features.** Goal mode with check gates and optional judge,
  session resume, automatic context compaction, parallel sub-agents, an inline
  TUI, scriptable batch output, and JSON stats.
- **Measured, not asserted.** The evaluation harness and raw logs live in
  [`eval/`](eval/README.md) and are reproducible.

## Benchmark snapshot

Measured on 2026-12-29 against four open-source harnesses on an
8-task Terminal-Bench-style subset
([`pi-terminal-bench`](https://github.com/latent-variable/pi-terminal-bench),
pinned commit `3ed9d09`). All systems used the same model and endpoint
(`opencode-go/deepseek-v4.1-flash` via OpenCode Go), 2 trials per task
(80 total runs), a fresh workspace and isolated HOME/XDG state per run, and a
180-second per-task timeout.

| Harness | Pass | Cost / success | Miss in / success | Output tokens | Cache hit | Median | p90 | ≤ 30 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **OneSH** | 16/16 | **$0.001435** | **3,867** | **22,249** | 64.23% | **11.36 s** | **21.80 s** | **16/16** |
| Pi | 16/16 | $0.001986 | 5,611 | 29,410 | 71.27% | 12.32 s | 28.24 s | 15/16 |
| Pi-Freehand | 16/16 | $0.002516 | 6,016 | 41,594 | 74.92% | 17.35 s | 73.63 s | 13/16 |
| OMP 19.8.15 | 16/16 | $0.002201 | 5,544 | 31,835 | 91.33% | 16.31 s | 37.73 s | 11/16 |
| mini-swe-agent 3.1.0 | 16/16 | $0.005154 | 9,021 | 98,053 | 82.01% | 42.85 s | 104.92 s | 4/16 |

OneSH is best on cost per success, uncached input per success, output tokens,
median/p90 latency, and successful tasks within 30 seconds. Every system solved
all tasks (16/16), so pure capability is tied on this subset; the 30-second
latency-constrained view is where OneSH separates.

**Read the numbers correctly:**

- This is a deliberately small, Docker-free 8-task subset, 2 trials/task, one
  model/endpoint. Costs are estimates from token counts and pinned `models.dev`
  pricing (input $0.15/M, output $0.60/M, cache read $0.003/M), not invoices.
- OneSH's token-weighted cache hit rate is lower because its fixed prefix is
  tiny and its trajectories are shorter. Within a session, median hit/previous
  input is 94.9%; the first and final requests account for 16.0% and 16.8% of
  misses because there is no later turn to reuse them. OneSH does not pad
  prefixes to improve the hit-rate ratio. Absolute miss per success is lowest.
- OMP's higher hit rate reflects a much larger repeated prefix and still costs
  more overall.

Full method, caveats, and raw logs: [eval/README.md](eval/README.md) and
[`eval/results/pi_terminal_bench_final.md`](eval/results/pi_terminal_bench_final.md).

## Build and test

Requirements:

- Linux x86_64 (tested on CachyOS; Debian is not verified in this release)
- Rust and Cargo (tested with `rustc 1.100.1`)
- GNU Bash and standard Unix utilities

```bash
# Full CLI bundle: fetch pinned binaries first if vendor/bundles is empty
./scripts/fetch-bundles.sh

cargo build --release
./target/release/onesh --version

# Default suite; live API tests are skipped unless explicitly opted in
cargo test -- --test-threads=1
```

The release binary embeds a pinned `models.dev` snapshot and pinned upstream CLI
releases (`rg`, `fd`, `jq`, `ast-grep`, `sd`) from `bundle.toml`. On first use,
these are extracted atomically under
`$XDG_DATA_HOME/onesh/bundles/<bundle-id>/bin/` together with `agent`,
`instructions`, and `search`. Concurrent first starts are serialized with a
lock. Fetched binaries live under `vendor/bundles/` and are ignored by git; run
`scripts/fetch-bundles.sh` before building the full CLI set. Without them, the
build still succeeds with the internal CLIs.

GitHub Actions CI (`.github/workflows/ci.yml`) runs on Linux x86_64 for pushes
to `main`, pull requests, and manual dispatches: fetch pinned bundles, check
`cargo fmt`, lint with `cargo clippy --all-targets -- -D warnings`, run
`cargo test -- --test-threads=1` (tmux installed for the TUI test), build the
release binary, smoke-test `--version` / `search --help`, and upload the binary
as an artifact. Live API tests are never run in CI because they require
`OPENCODE_API_KEY`.

Optional live smoke test (makes 100 live API requests and requires
`OPENCODE_API_KEY`):

```bash
ONESH_P0_LIVE=1 ONESH_P0_STEPS=100 \
  cargo test --release --test p0_live_api -- --nocapture
```

## Usage

```bash
# Batch: answer on stdout, progress on stderr
onesh -p "Fix the failing tests and report what you verified"
onesh -C ./backend --model opencode-go/deepseek-v4.1-flash -p "Add input validation"
onesh --verbose -p "..."               # include one-line tool output previews

# Machine-readable output
onesh -p "..." --json

# Goal mode: GOAL.md is injected once as the initial request
onesh --goal GOAL.md --check 'python3 -m unittest' --judge inherit
onesh --goal GOAL.md --judge opencode-go/deepseek-v4.1-flash

# Sessions
onesh --resume                              # list sessions for this workspace
onesh --resume --all                        # list sessions in all workspaces
onesh --resume <session-id-or-prefix> -p "continue"

# Interactive inline TUI (TTY only; /help lists commands and keys)
onesh

# Helper CLIs (also on the model's bundled PATH)
instructions src/main.py                   # applicable AGENTS.md files
agent -C backend "investigate API"         # depth-limited child session
search "rust borrow checker"               # independent search API call
```

In the TUI, assistant text streams live above the input; tool commands show
their exit status and a one-line output preview; `/help` lists slash commands
and keybindings; `Up`/`Down` recall input history on a single-line prompt and
move within multiline input. In batch mode, stdout stays reserved for the final
answer, `--verbose` adds one-line tool output previews, and assistant streaming
shows a concise live tail on a TTY (or a character-count summary in logs).
`onesh --version` prints only the version; add `--verbose` for bundle details.

The model tool is always `bash(command, timeout_s?)`. Commands run in one
persistent shell: cwd, variables, functions, and background jobs survive across
calls. `timeout_s` is optional and accepts 1–86,400 seconds; the configurable
default is 120 seconds (`command_timeout_secs = 0` disables it).

A successful tool result is the raw stdout/stderr followed by a compact status
meter, for example:

```text
...command output...
[m] t4 ctx 1843 (hit 512 / miss 1331) tot 9.2k/1.1k (hit 61%) $0.00121 4.8s
```

The meter reports turn, context size, cache read/uncached tokens, cumulative
input/output, estimated cost, and elapsed time. Set
`tools.status_meter = false` to disable it. Failed commands append the exit code;
timeouts and interrupts are reported explicitly.

## Configuration and XDG paths

`config.example.toml` documents all keys. The default OpenCode Go provider uses:

```toml
model = "opencode-go/deepseek-v4.1-flash"

[providers.opencode-go]
base_url = "https://opencode.ai/inference/go/openai/v1"
api = "openai"
api_key_env = "OPENCODE_API_KEY"
```

For reasoning models on OpenCode Go, the default request shape is the one
verified with Pi/Freehand: `thinking = true`, `reasoning_effort = "high"`, and
`max_tokens` set from the model's output limit. Override
`[providers.opencode-go]` settings as needed. For custom or local
OpenAI-compatible endpoints, set `base_url` and either `auth = "none"` or an
`auth_command` (stdout is trimmed and never logged). Credentials are read from
environment variables; API-key environment variables are stripped from the
persistent shell.

Paths follow XDG:

| Purpose | Path |
|---|---|
| Config | `$XDG_CONFIG_HOME/onesh/config.toml` (`~/.config/onesh/config.toml`) |
| Data (bundles, bin) | `$XDG_DATA_HOME/onesh/` |
| State (sessions, history, logs) | `$XDG_STATE_HOME/onesh/` |
| Cache (models, temp artifacts) | `$XDG_CACHE_HOME/onesh/` |

Sessions are JSONL files under
`$XDG_STATE_HOME/onesh/sessions/<workspace-sha>/<session-id>.jsonl` and are
written with mode `0600`.

Model resolution order:

1. `[models.overrides]`
2. `[providers.<p>]`, then `[providers.<p>.models]`
3. cached or bundled `models.dev` snapshot

Unknown model IDs are accepted when a context limit is supplied manually. The
catalog refresh runs in the background every `refresh_hours`; a failed refresh
keeps the current snapshot.

## How it fits together

- `src/agent_loop.rs` runs the one-tool loop and renders compact tool results.
- `src/shell.rs` owns the persistent Bash session, timeouts, cancellation, and
  state recovery after shell death.
- `src/prompt.rs` holds the fixed system prompt and `bash` tool definition.
- `src/session.rs` provides append-only JSONL sessions and resume.
- `src/compact.rs` and `src/goal.rs` implement context compaction and long-running
  goal checks.
- `src/agent_cli.rs`, `src/instructions.rs`, `src/search.rs` implement the
  CLI helpers.
- `src/tui.rs` implements the interactive TUI.

The design contract is in
[`OneSH-Development-Plan-v1.1.md`](OneSH-Development-Plan-v1.1.md); current
verification state is in [`STATUS.md`](STATUS.md).

## Evaluation

Benchmark harnesses, task lists, results, and raw logs are in
[`eval/`](eval/README.md). Upstream task definitions are fetched from pinned
external repositories as documented there:

- **Aider Polyglot Python subset**: 12 Exercism exercises (visible tests), with
  OneSH A/B baselines and cross-harness comparison.
- **Hard suite**: 12 longer multi-file bug-fix, specification, exploration, and
  goal tasks; 2 trials/task.
- **Terminal-Bench-style subset**: the 8-task, 2-trial, 5-system snapshot above.
- **Protocol and performance probes**: 100 consecutive live tool calls, startup
  latency, fixed-prompt overhead, reasoning ablations, and raw JSON logs.

No container runtime is required for the checked-in suites. The repository has
no Docker/Podman dependency.

## Security model

OneSH is **YOLO by design**: there is no approval UI and no sandbox. The model
runs commands as the invoking OS user. Use a dedicated user or container where
isolation is required. Child depth and concurrency slots limit accidental
recursion and runaway parallelism; they are not a security boundary.

OneSH does not implement its own OAuth flow, sandbox, or multi-tool protocol.
OAuth can be delegated to an external command with `auth_command`.

## Known v0.1 limits

- Linux x86_64 is verified; Debian is the intended first distribution target but
  was not available in the verification environment.
- Provider-native compaction and image input are disabled; OneSH uses automatic
  summary compaction with split summaries on context overflow.
- Freehand-style model-editable transcript/context is not implemented. The
  fixed prompt, model-controlled `timeout_s`, compact tool results, `[m]` status
  meter, and provider reasoning defaults are implemented.
- Search supports Tavily and Brave; an unconfigured provider returns a clear
  reason.
- Shell completions and man pages are not included in v0.1; `onesh --help`,
  subcommand `--help`, and this README are the CLI reference.
- The current benchmark subset reaches 16/16 for every tested harness, so
  capability-only separation at higher difficulty is still unverified.

## Project layout

```text
.github/         CI workflow (fetch bundles, fmt, clippy, tests, release build)
src/             Rust implementation (one-tool loop, shell, provider, session, TUI)
tests/           Integration tests (P0–P6) and mock/live API suites
eval/            Benchmark harnesses, task definitions, results, raw logs
assets/          Pinned models.dev snapshot embedded at build time, plus the project icon
licenses/        Third-party license texts
bundle.toml      Pinned CLI bundle manifest
config.example.toml
scripts/         Bundle fetch script
STATUS.md        Measured verification state and known gaps
THIRD_PARTY_LICENSES.md
```

## License

OneSH is released under the [MIT License](LICENSE). Bundled third-party CLI
binaries and the `models.dev` snapshot retain their own licenses; see
[`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) and [`licenses/`](licenses/).
