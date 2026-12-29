Model: `opencode-go/deepseek-v4.1-flash` — endpoint `https://opencode.ai/inference/go/openai/v1` — runs per task: 3

### Aggregate

| Metric | OneSH | OMP | Ratio OneSH/OMP |
|---|---:|---:|---:|
| runs | 60 | 60 | 1.000 |
| successes | 60 | 59 | 1.017 |
| success_rate | 1.000000 | 0.983300 | 1.017 |
| prompt_tokens_total | 402999 | 2774922 | 0.145 |
| miss_input_tokens | 156343 | 219402 | 0.713 |
| cache_hit_tokens | 246656 | 2555520 | 0.097 |
| cache_hit_rate | 0.612100 | 0.920900 | 0.665 |
| cost_usd_total | 0.056990 | 0.062045 | 0.919 |
| miss_input_per_success | 2605.700000 | 3718.700000 | 0.701 |
| cost_per_success_usd | 0.000950 | 0.001052 | 0.903 |
| elapsed_median_sec | 10.017000 | 9.811000 | 1.021 |
| elapsed_p90_sec | 29.935000 | 21.416000 | 1.398 |
| timeouts | 0 | 0 | — |
| check_failures | 0 | 1 | 0.000 |
| process_failures | 0 | 0 | — |

### By category

#### bug_fix

| Metric | OneSH | OMP |
|---|---:|---:|
| success_rate | 1.000000 | 1.000000 |
| miss_input_tokens | 26248 | 37508 |
| cache_hit_tokens | 37120 | 545536 |
| cache_hit_rate | 0.585800 | 0.935700 |
| cost_usd_total | 0.008159 | 0.009890 |
| elapsed_median_sec | 8.644000 | 8.171000 |

#### exploration

| Metric | OneSH | OMP |
|---|---:|---:|
| success_rate | 1.000000 | 1.000000 |
| miss_input_tokens | 17201 | 57056 |
| cache_hit_tokens | 14848 | 380544 |
| cache_hit_rate | 0.463300 | 0.869600 |
| cost_usd_total | 0.005335 | 0.012057 |
| elapsed_median_sec | 7.401000 | 9.869000 |

#### long_goal

| Metric | OneSH | OMP |
|---|---:|---:|
| success_rate | 1.000000 | 0.916700 |
| miss_input_tokens | 62106 | 40481 |
| cache_hit_tokens | 92160 | 526336 |
| cache_hit_rate | 0.597400 | 0.928600 |
| cost_usd_total | 0.022632 | 0.015461 |
| elapsed_median_sec | 18.507000 | 11.681000 |

#### multi_file_edit

| Metric | OneSH | OMP |
|---|---:|---:|
| success_rate | 1.000000 | 1.000000 |
| miss_input_tokens | 31857 | 64365 |
| cache_hit_tokens | 72448 | 511232 |
| cache_hit_rate | 0.694600 | 0.888200 |
| cost_usd_total | 0.013295 | 0.015178 |
| elapsed_median_sec | 14.141000 | 10.343000 |

#### parallel_investigation

| Metric | OneSH | OMP |
|---|---:|---:|
| success_rate | 1.000000 | 1.000000 |
| miss_input_tokens | 18931 | 19992 |
| cache_hit_tokens | 30080 | 591872 |
| cache_hit_rate | 0.613700 | 0.967300 |
| cost_usd_total | 0.007568 | 0.009459 |
| elapsed_median_sec | 8.393000 | 11.921000 |

### Operational notes

- OneSH runs with `used_instructions_cli=true`: 25/60
- OneSH runs with `used_agent_cli=true`: 0/60
- Per-run records: `eval/results/comparison.json`; raw logs: `eval/results/logs/`.

Wrote eval/results/comparison.md
