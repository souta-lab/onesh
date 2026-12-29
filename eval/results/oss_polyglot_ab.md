# aider_polyglot_python_subset  runs=24  model=opencode-go/deepseek-v4.1-flash
| System | Success | Miss in | Hit in | Hit rate | Output | Cost $ | Miss/ok | Cost/ok $ | Req | Tools | Median s | p90 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| onesh | 24/24 | 130943 | 243968 | 0.6507 | 51811 | 0.051460 | 5456.0 | 0.00214416 | 93 | 75 | 20.312 | 32.322 |

## A/B: onesh (eval/results/oss_polyglot_ab_baseline.json -> eval/results/oss_polyglot_ab_improved.json)
- successes: 24/24 -> 24/24
- miss_input_tokens: 130943 -> 124769 (-4.7%)
- cache_hit_tokens: 243968 -> 190592 (-21.9%)
- cache_hit_rate: 0.6507 -> 0.6044 (-7.1%)
- output_tokens: 51811 -> 41806 (-19.3%)
- cost_usd_total: 0.05145996 -> 0.04437071 (-13.8%)
- requests_total: 93 -> 83 (-10.8%)
- tool_calls_total: 75 -> 60 (-20.0%)
- elapsed_median_sec: 20.312 -> 14.928 (-26.5%)
- elapsed_p90_sec: 32.322 -> 25.085 (-22.4%)
# aider_polyglot_python_subset  runs=24  model=opencode-go/deepseek-v4.1-flash
| System | Success | Miss in | Hit in | Hit rate | Output | Cost $ | Miss/ok | Cost/ok $ | Req | Tools | Median s | p90 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| onesh | 24/24 | 124769 | 190592 | 0.6044 | 41806 | 0.044371 | 5198.7 | 0.00184878 | 83 | 60 | 14.928 | 25.085 |
