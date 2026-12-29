# Analysis: eval/results/hard_comparison.json (opencode-go/deepseek-v4.1-flash, 2 runs/task)

## Per-task

| Task | Cat | omp ok/cost/miss/req/t | onesh ok/cost/miss/req/t |
|---|---|---:|---:|
| hard_duration_spec | spec_implementation | 2/2 $0.0023 2508 5.5 22s | 2/2 $0.0048 6347 10.0 48s |
| hard_goal_project_fix | long_goal | 2/2 $0.0013 2312 3.5 11s | 2/2 $0.0039 8066 7.0 36s |
| hard_goal_taskstore | long_goal | 2/2 $0.0032 5240 4.5 42s | 2/2 $0.0113 16605 13.0 109s |
| hard_interval_merge | spec_implementation | 2/2 $0.0011 1866 4.0 11s | 2/2 $0.0016 2616 4.5 16s |
| hard_lru_bug | bug_fix | 2/2 $0.0008 1728 4.0 9s | 2/2 $0.0018 3564 6.5 23s |
| hard_parallel_five_bugs | parallel | 2/2 $0.0018 4056 5.0 20s | 2/2 $0.0027 6220 7.0 23s |
| hard_query_bug | bug_fix | 2/2 $0.0009 1882 5.0 12s | 2/2 $0.0015 3328 6.0 16s |
| hard_refactor_signature | multi_file_edit | 2/2 $0.0014 2684 5.0 19s | 2/2 $0.0018 3325 6.5 21s |
| hard_research_synthesis | parallel | 2/2 $0.0010 2910 5.0 14s | 2/2 $0.0024 5566 7.0 33s |
| hard_search_many_files | exploration | 2/2 $0.0013 6104 4.5 8s | 2/2 $0.0008 2048 4.5 13s |
| hard_shell_checks | bug_fix | 2/2 $0.0017 2510 5.0 18s | 2/2 $0.0016 2884 5.5 21s |
| hard_trace_chain | exploration | 2/2 $0.0007 1506 5.0 13s | 2/2 $0.0006 1576 4.0 14s |

## Failures

(none)

## Operational diagnostics

### omp: 24/24 success
- requests: mean=4.67 median=5.00
- tool_calls: mean=5.62 median=4.00
- elapsed_sec: mean=16.54 median=13.62
  - bug_fix: 6/6 miss=12239 hit_rate=0.9598182480769294 cost=$0.006829
  - exploration: 4/4 miss=15220 hit_rate=0.923132866002707 cost=$0.004045
  - long_goal: 4/4 miss=15104 hit_rate=0.9203241053342336 cost=$0.008833
  - multi_file_edit: 2/2 miss=5368 hit_rate=0.951345080124719 cost=$0.002841
  - parallel: 4/4 miss=13933 hit_rate=0.9389452465984531 cost=$0.005667
  - spec_implementation: 4/4 miss=8747 hit_rate=0.9585927107643804 cost=$0.006792
### onesh: 24/24 success
- requests: mean=6.79 median=6.00
- tool_calls: mean=6.42 median=6.00
- elapsed_sec: mean=31.14 median=20.30
- used_instructions_cli: 10 / 24
- used_agent_cli: 1 / 24
- total compactions: 0
- shell_state_lost events: 1
  - bug_fix: 6/6 miss=19552 hit_rate=0.6486486486486487 cost=$0.009799
  - exploration: 4/4 miss=7250 hit_rate=0.6110932303400922 cost=$0.002689
  - long_goal: 4/4 miss=49341 hit_rate=0.7665867192711068 cost=$0.030441
  - multi_file_edit: 2/2 miss=6650 hit_rate=0.7047331498090755 cost=$0.003613
  - parallel: 4/4 miss=23572 hit_rate=0.7006350012700026 cost=$0.010144
  - spec_implementation: 4/4 miss=17925 hit_rate=0.7416439659272711 cost=$0.012788
