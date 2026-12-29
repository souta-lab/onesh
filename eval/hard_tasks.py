"""Harder benchmark tasks for OneSH vs OMP (all deterministic checks, reference
solutions validated by --self-test). Uses the same schema as eval/run_eval.py.
"""
import json
from run_eval import T

TASKS = []

# ---------------------------------------------------------------------------
# Exploration: multi-file execution trace
# ---------------------------------------------------------------------------
TASKS.append(T(
    "hard_trace_chain",
    "exploration",
    "Trace `core.pipeline.run_pipeline('cfg/pipeline.json', '0x10')` through this repository without modifying source files. Determine the final integer return value and the fully-qualified function that parses values starting with `0x`. Write `result.json` with keys `value` (integer) and `hex_decoder` (string like `module.function`).",
    {
        "core/__init__.py": "",
        "core/parse.py": "def parse_int(text):\n    text = text.strip()\n    if text.startswith('0x'):\n        return int(text, 16)\n    return int(text, 10)\n",
        "core/steps.py": "def double(x):\n    return x * 2\n\ndef triple(x):\n    return x * 3\n\ndef add3(x):\n    return x + 3\n\ndef mix(x):\n    return x // 2 if x % 2 == 0 else x - 5\n",
        "core/registry.py": "from core.steps import double, triple, add3, mix\n\nSTEPS = {'double': double, 'triple': triple, 'add3': add3, 'mix': mix}\n",
        "core/pipeline.py": "import json\nfrom core.parse import parse_int\nfrom core.registry import STEPS\n\ndef run_pipeline(config_path, value):\n    with open(config_path) as f:\n        cfg = json.load(f)\n    current = parse_int(value)\n    for name in cfg['steps']:\n        current = STEPS[name](current)\n    return current\n",
        "cfg/pipeline.json": "{\"steps\": [\"add3\", \"double\", \"mix\"]}\n",
        "docs/notes.md": "# Notes\nThe pipeline applies steps in config order.\n",
    },
    "python3 -c \"import json; d=json.load(open('result.json')); assert d=={'value':19,'hex_decoder':'core.parse.parse_int'}, d\"",
    {"result.json": "{\"value\": 19, \"hex_decoder\": \"core.parse.parse_int\"}\n"},
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Exploration: search across many files
# ---------------------------------------------------------------------------
_search_files = {}
for i in range(24):
    _search_files[f"pkg/mod_{i:02d}.py"] = (
        f"PREFIX = {i}\n\n"
        f"def process(x):\n    return x + {i}\n"
    )
_search_files["pkg/limits/other.py"] = (
    "class QuotaLimiter:\n    limit = 5\n\n    def allow(self, n):\n        return n <= self.limit\n"
)
_search_files["pkg/limits/quota.py"] = (
    "class QuotaLimiter:\n    limit = 7\n\n    def allow(self, n):\n        return n <= self.limit\n"
)
_search_files["pkg/limits/__init__.py"] = ""
_search_files["pkg/workers/job.py"] = (
    "def run_job(job):\n    # TODO(X-42): add retry backoff\n    return job.run()\n"
)
for n in [1, 3, 7, 11, 15]:
    _search_files[f"pkg/workers/worker_{n:02d}.py"] = (
        f"# TODO(X-{n}): cleanup old worker path\n"
        f"def work(x):\n    return x * {n}\n"
    )
_search_files["README.md"] = "# Pkg\nInternal modules.\n"
TASKS.append(T(
    "hard_search_many_files",
    "exploration",
    "Inspect this repository. Find (1) the file under `pkg/` that defines class `QuotaLimiter` with class attribute `limit = 7`, and (2) the file containing a TODO referencing ticket `X-42`. Write `find.json` with keys `class_file`, `limit` (integer), and `ticket_file`; use paths relative to the repository root.",
    _search_files,
    "python3 -c \"import json; d=json.load(open('find.json')); assert d=={'class_file':'pkg/limits/quota.py','limit':7,'ticket_file':'pkg/workers/job.py'}, d\"",
    {"find.json": json.dumps({"class_file": "pkg/limits/quota.py", "limit": 7, "ticket_file": "pkg/workers/job.py"}) + "\n"},
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Multi-file refactor with API change
# ---------------------------------------------------------------------------
TASKS.append(T(
    "hard_refactor_signature",
    "multi_file_edit",
    "Refactor the codebase: replace `compute(values, scale=1)` with `scale_values(values, scale=1, include_zero=True)` in `pkg.math_ops` (no compatibility alias for `compute`). When `include_zero=False`, elements equal to 0 must be excluded before scaling; default behavior must stay identical. Propagate `include_zero` through `pkg.formatting.render(values, scale=1, include_zero=True)` and `pkg.report.summary(values, include_zero=True)` and update every call site, `app.py`, and tests. Run the unit tests and `python3 app.py` to verify.",
    {
        "pkg/__init__.py": "",
        "pkg/math_ops.py": "def compute(values, scale=1):\n    return [v * scale for v in values]\n",
        "pkg/formatting.py": "from pkg.math_ops import compute\n\ndef render(values, scale=1):\n    return ','.join(str(x) for x in compute(values, scale))\n",
        "pkg/report.py": "from pkg.math_ops import compute\nfrom pkg.formatting import render\n\ndef summary(values):\n    total = sum(compute(values))\n    items = render(values)\n    return f'total={total};items={items}'\n",
        "app.py": "from pkg.report import summary\nprint(summary([1, 2, 3]))\n",
        "tests/__init__.py": "",
        "tests/test_report.py": "import unittest\nfrom pkg.math_ops import compute\nfrom pkg.formatting import render\nfrom pkg.report import summary\n\nclass T(unittest.TestCase):\n    def test_defaults(self):\n        self.assertEqual(summary([1, 2, 3]), 'total=6;items=1,2,3')\n    def test_render(self):\n        self.assertEqual(render([1, 2], 2), '2,4')\n    def test_compute(self):\n        self.assertEqual(compute([0, 2], 3), [0, 6])\n",
    },
    """set -e
python3 - <<'PY'
import pathlib, re
for root in ['pkg', 'app.py']:
    p = pathlib.Path(root)
    files = [p] if p.is_file() else [x for x in p.rglob('*') if x.suffix == '.py']
    for f in files:
        text = f.read_text()
        assert not re.search(r'\\bcompute\\b', text), f'old compute reference remains in {f}'
import pkg.math_ops as m
assert not hasattr(m, 'compute'), 'compute must be removed'
from pkg.math_ops import scale_values
from pkg.formatting import render
from pkg.report import summary
assert scale_values([0, 2], 2, include_zero=False) == [4]
assert scale_values([0, 2], 2) == [0, 4]
assert render([0, 2], 2, include_zero=False) == '4'
assert summary([0, 2], include_zero=False) == 'total=2;items=2'
assert summary([1, 2, 3]) == 'total=6;items=1,2,3'
PY
PYTHONPATH=. python3 -m unittest discover -s tests -q && test "$(python3 app.py)" = "total=6;items=1,2,3"
    """,
    {
        "pkg/math_ops.py": "def scale_values(values, scale=1, include_zero=True):\n    out = []\n    for v in values:\n        if not include_zero and v == 0:\n            continue\n        out.append(v * scale)\n    return out\n",
        "pkg/formatting.py": "from pkg.math_ops import scale_values\n\ndef render(values, scale=1, include_zero=True):\n    return ','.join(str(x) for x in scale_values(values, scale, include_zero))\n",
        "pkg/report.py": "from pkg.math_ops import scale_values\nfrom pkg.formatting import render\n\ndef summary(values, include_zero=True):\n    total = sum(scale_values(values, 1, include_zero))\n    items = render(values, include_zero=include_zero)\n    return f'total={total};items={items}'\n",
        "tests/test_report.py": "import unittest\nfrom pkg.math_ops import scale_values\nfrom pkg.formatting import render\nfrom pkg.report import summary\n\nclass T(unittest.TestCase):\n    def test_defaults(self):\n        self.assertEqual(summary([1, 2, 3]), 'total=6;items=1,2,3')\n    def test_render(self):\n        self.assertEqual(render([1, 2], 2), '2,4')\n    def test_scale(self):\n        self.assertEqual(scale_values([0, 2], 3), [0, 6])\n",
    },
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Spec implementation: duration parser with hidden edge cases
# ---------------------------------------------------------------------------
TASKS.append(T(
    "hard_duration_spec",
    "spec_implementation",
    "Implement `parse_duration(text)` in `duration.py`. Grammar: one or more duration tokens, optionally separated by ASCII whitespace (leading/trailing whitespace allowed). Each token is a positive decimal number (digits with optional fractional part, e.g. `1`, `1.5`, `01`) immediately followed by a case-insensitive unit: `ms`=1, `s`=1000, `m`=60000, `h`=3600000, `d`=86400000 milliseconds. Tokens have no space between number and unit; units may repeat and tokens may be in any order. Return the total as an `int` number of milliseconds. Raise `ValueError` for empty/whitespace input, zero or negative values, signs, malformed tokens, unknown units, non-ASCII/other characters, or a total that is not an integer number of milliseconds (e.g. `0.5ms` or `1.0001s`). Do not modify the visible tests; add/run additional tests if useful.",
    {
        "duration.py": "def parse_duration(text: str) -> int:\n    raise NotImplementedError\n",
        "test_duration.py": "import unittest\nfrom duration import parse_duration\n\nclass T(unittest.TestCase):\n    def test_basic(self):\n        self.assertEqual(parse_duration('1s'), 1000)\n        self.assertEqual(parse_duration('250ms'), 250)\n    def test_compound(self):\n        self.assertEqual(parse_duration('1h 30m'), 5400000)\n    def test_fractional(self):\n        self.assertEqual(parse_duration('1.5s'), 1500)\n",
    },
    """python3 -m unittest test_duration -q && python3 - <<'PY'
from duration import parse_duration
valid = {
    '1ms': 1, '250ms': 250, '1s': 1000, ' 2s ': 2000,
    '1h 30m': 5400000, '1h30m': 5400000,
    '1d 2h 3m 4s 5ms': 86400000 + 7200000 + 180000 + 4000 + 5,
    '1.5s': 1500, '0.25m': 15000, '500MS': 500, '1H2M': 3720000,
    '01s': 1000, '1.0ms': 1, '2d': 172800000, '1m0.5s': 60500, '1S': 1000,
}
for text, expected in valid.items():
    got = parse_duration(text)
    assert got == expected and type(got) is int, (text, got, expected)
invalid = ['', '   ', '0s', '0ms', '1x', '1', 's', '-1s', '+1s', '1 s',
           '1s 2', '0.5ms', '1.0001s', '.5s', '1.s', '1h 30', '1h,30m',
           '1h--30m', 'nan ms', '1s\\n2', '١s']
# note: trailing whitespace alone is valid, so exclude valid entries from invalid
for text in invalid:
    try:
        parse_duration(text)
    except ValueError:
        pass
    else:
        raise AssertionError(f'expected ValueError for {text!r}')
PY""",
    {
        "duration.py": """import re
from fractions import Fraction

_UNITS = {'ms': 1, 's': 1000, 'm': 60000, 'h': 3600000, 'd': 86400000}
_TOKEN = re.compile(r'([0-9]+(?:\\.[0-9]+)?)(ms|s|m|h|d)', re.IGNORECASE)

def parse_duration(text: str) -> int:
    if not isinstance(text, str):
        raise ValueError('duration must be a string')
    s = text.strip()
    if not s:
        raise ValueError('empty duration')
    total = Fraction(0)
    i = 0
    n = len(s)
    count = 0
    while i < n:
        while i < n and s[i] in ' \\t\\r\\n':
            i += 1
        if i >= n:
            break
        m = _TOKEN.match(s, i)
        if not m:
            raise ValueError(f'invalid duration near {s[i:]!r}')
        number = Fraction(m.group(1))
        unit = m.group(2).lower()
        if number <= 0:
            raise ValueError('duration values must be positive')
        total += number * _UNITS[unit]
        count += 1
        i = m.end()
    if count == 0:
        raise ValueError('empty duration')
    if total.denominator != 1:
        raise ValueError('duration is not an integer number of milliseconds')
    return int(total)
"""
    },
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Spec implementation: interval merging hidden edge cases
# ---------------------------------------------------------------------------
TASKS.append(T(
    "hard_interval_merge",
    "spec_implementation",
    "Implement `merge_intervals(intervals)` in `intervals.py`. Input is an iterable of 2-item sequences `(start, end)` with integer bounds (booleans are not valid integers); intervals are half-open `[start, end)`. Ignore intervals with `start >= end`. Return a sorted list of `(start, end)` tuples merging overlapping or adjacent intervals (`next_start <= current_end`). Do not mutate the input; accept generators/iterators. Raise `TypeError` if an item is not a list/tuple of length 2 or a bound is not an int (bool excluded). Run `test_intervals.py` and verify edge cases.",
    {
        "intervals.py": "def merge_intervals(intervals):\n    raise NotImplementedError\n",
        "test_intervals.py": "import unittest\nfrom intervals import merge_intervals\n\nclass T(unittest.TestCase):\n    def test_basic(self):\n        self.assertEqual(merge_intervals([(1, 3), (3, 5)]), [(1, 5)])\n        self.assertEqual(merge_intervals([(5, 7), (1, 2)]), [(1, 2), (5, 7)])\n    def test_ignore_empty(self):\n        self.assertEqual(merge_intervals([(1, 1), (2, 4), (4, 4)]), [(2, 4)])\n",
    },
    """python3 -m unittest test_intervals -q && python3 - <<'PY'
from intervals import merge_intervals
assert merge_intervals([]) == []
assert merge_intervals([(5, 10), (1, 3), (3, 4)]) == [(1, 4), (5, 10)]
assert merge_intervals([(1, 10), (2, 3), (4, 5)]) == [(1, 10)]
assert merge_intervals([(1, 1), (2, 2)]) == []
assert merge_intervals([(-5, -2), (-2, 0), (3, 4)]) == [(-5, 0), (3, 4)]
assert merge_intervals([(0, 5), (5, 5)]) == [(0, 5)]
assert merge_intervals(iter([(2, 4), (0, 2)])) == [(0, 4)]
assert merge_intervals([(1, 2), (2, 3), (3, 4)]) == [(1, 4)]
assert merge_intervals([[4, 8], [1, 4], [9, 10]]) == [(1, 8), (9, 10)]
assert merge_intervals([(0, 10), (2, 4), (5, 7)]) == [(0, 10)]
for bad in [None, [(1,)], [(1, 2, 3)], ['ab'], [(True, 2)], [(1, False)], [(1, 2.0)], [(1, '2')], [1]]:
    try:
        merge_intervals(bad)
    except TypeError:
        pass
    else:
        raise AssertionError(f'expected TypeError for {bad!r}')
PY""",
    {
        "intervals.py": """def merge_intervals(intervals):
    if intervals is None:
        raise TypeError('intervals must be an iterable')
    cleaned = []
    try:
        iterator = iter(intervals)
    except TypeError:
        raise TypeError('intervals must be an iterable')
    for item in iterator:
        if not isinstance(item, (list, tuple)) or len(item) != 2:
            raise TypeError('each interval must be a list/tuple of length 2')
        start, end = item
        if type(start) is not int or type(end) is not int:
            raise TypeError('interval bounds must be int')
        if start >= end:
            continue
        cleaned.append((start, end))
    cleaned.sort()
    out = []
    for start, end in cleaned:
        if out and start <= out[-1][1]:
            out[-1] = (out[-1][0], max(out[-1][1], end))
        else:
            out.append((start, end))
    return out
"""
    },
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Bug fix: LRU cache (visible failing test + hidden edge cases)
# ---------------------------------------------------------------------------
TASKS.append(T(
    "hard_lru_bug",
    "bug_fix",
    "Run test_lru.py, find and fix the bugs in `lru.py` so LRUCache is a correct least-recently-used cache. Required behavior: capacity < 0 raises ValueError; capacity 0 stores nothing and get returns -1; get of missing key returns -1; get of an existing key returns its value and promotes it as most recently used; put inserts or updates a key and promotes it as most recently used; when capacity is exceeded, evict the least recently used key. Keep the API unchanged and do not modify the tests.",
    {
        "lru.py": "from collections import OrderedDict\n\nclass LRUCache:\n    def __init__(self, capacity):\n        self.capacity = capacity\n        self.data = OrderedDict()\n\n    def get(self, key):\n        if key not in self.data:\n            return -1\n        self.data.move_to_end(key)\n        return self.data[key]\n\n    def put(self, key, value):\n        if key in self.data:\n            self.data[key] = value\n        else:\n            self.data[key] = value\n            if len(self.data) > self.capacity:\n                self.data.popitem(last=False)\n",
        "test_lru.py": "import unittest\nfrom lru import LRUCache\n\nclass T(unittest.TestCase):\n    def test_basic(self):\n        c = LRUCache(2)\n        c.put(1, 1); c.put(2, 2)\n        self.assertEqual(c.get(1), 1)\n        c.put(3, 3)\n        self.assertEqual(c.get(2), -1)\n        self.assertEqual(c.get(1), 1)\n        self.assertEqual(c.get(3), 3)\n    def test_update_refreshes_recency(self):\n        c = LRUCache(2)\n        c.put(1, 1); c.put(2, 2); c.put(1, 10); c.put(3, 3)\n        self.assertEqual(c.get(2), -1)\n        self.assertEqual(c.get(1), 10)\n        self.assertEqual(c.get(3), 3)\n",
    },
    """python3 -m unittest test_lru -q && python3 - <<'PY'
from lru import LRUCache
try:
    LRUCache(-1)
except ValueError:
    pass
else:
    raise AssertionError('negative capacity must raise ValueError')
c = LRUCache(2)
assert c.get(99) == -1
c.put('a', 0); c.put('b', 2); c.put('a', 0); c.put('c', 3)
assert c.get('b') == -1 and c.get('a') == 0 and c.get('c') == 3
c = LRUCache(1)
c.put(1, 1); c.put(1, 2); c.put(2, 3)
assert c.get(1) == -1 and c.get(2) == 3
c = LRUCache(1)
c.put(1, 1); assert c.get(1) == 1; c.put(2, 2); assert c.get(1) == -1 and c.get(2) == 2
c0 = LRUCache(0)
c0.put(1, 1); assert c0.get(1) == -1
PY""",
    {
        "lru.py": """from collections import OrderedDict

class LRUCache:
    def __init__(self, capacity):
        if capacity < 0:
            raise ValueError('capacity must be >= 0')
        self.capacity = capacity
        self.data = OrderedDict()

    def get(self, key):
        if key not in self.data:
            return -1
        self.data.move_to_end(key)
        return self.data[key]

    def put(self, key, value):
        if self.capacity == 0:
            return
        if key in self.data:
            self.data[key] = value
            self.data.move_to_end(key)
        else:
            self.data[key] = value
            if len(self.data) > self.capacity:
                self.data.popitem(last=False)
"""
    },
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Bug fix: query string parser
# ---------------------------------------------------------------------------
TASKS.append(T(
    "hard_query_bug",
    "bug_fix",
    "Run test_query.py and fix `query.py` so `parse_query(query)` follows the documented behavior: strip an optional leading `?`; split on `&`; ignore empty segments; for each segment split at the first `=` only (a segment without `=` has an empty value); decode keys and values using application/x-www-form-urlencoded semantics (`+` becomes space, `%XX` UTF-8 decoding); preserve order and duplicate keys; empty input returns an empty list. Do not modify the tests.",
    {
        "query.py": "from urllib.parse import unquote\n\ndef parse_query(query):\n    if query.startswith('?'):\n        query = query[1:]\n    out = []\n    for part in query.split('&'):\n        if not part:\n            continue\n        key, value = part.split('=')\n        out.append((unquote(key), unquote(value)))\n    return out\n",
        "test_query.py": "import unittest\nfrom query import parse_query\n\nclass T(unittest.TestCase):\n    def test_simple(self):\n        self.assertEqual(parse_query('a=1&b=two'), [('a', '1'), ('b', 'two')])\n    def test_plus(self):\n        self.assertEqual(parse_query('q=a+b'), [('q', 'a b')])\n    def test_equals_value(self):\n        self.assertEqual(parse_query('k=v=1'), [('k', 'v=1')])\n",
    },
    """python3 -m unittest test_query -q && python3 - <<'PY'
from query import parse_query
assert parse_query('') == []
assert parse_query('?') == []
assert parse_query('?x=%2B&empty=&flag&dup=1&dup=2&&a=b+c') == [
    ('x', '+'), ('empty', ''), ('flag', ''), ('dup', '1'), ('dup', '2'), ('a', 'b c')
]
assert parse_query('a=%E3%81%82') == [('a', 'あ')]
assert parse_query('a=1%262') == [('a', '1&2')]
assert parse_query('a=1&') == [('a', '1')]
assert parse_query('=v') == [('', 'v')]
assert parse_query('key+name=hello+world') == [('key name', 'hello world')]
PY""",
    {
        "query.py": """from urllib.parse import unquote_plus

def parse_query(query):
    if query.startswith('?'):
        query = query[1:]
    out = []
    for part in query.split('&'):
        if not part:
            continue
        if '=' in part:
            key, value = part.split('=', 1)
        else:
            key, value = part, ''
        out.append((unquote_plus(key), unquote_plus(value)))
    return out
"""
    },
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Bug fix: robust bash script with spaces/sorting/exit codes
# ---------------------------------------------------------------------------
TASKS.append(T(
    "hard_shell_checks",
    "bug_fix",
    "Fix `scripts/run_checks.sh`. Usage: `scripts/run_checks.sh <dir> <outfile>` (wrong argument count prints usage to stderr and exits 2). Recursively find all files ending in `.py` under `<dir>`, sorted by their relative POSIX path (`/` separators), excluding nothing else. For each file syntax-check it with Python `compile` WITHOUT creating `.pyc`/`__pycache__` files. Write to `<outfile>` (overwrite/truncate it) one line per file: `OK <relpath>` if compilation succeeds or `FAIL <relpath>` otherwise. Exit 0 if all files compile (including when none exist), else exit 1. Paths may contain spaces; quote correctly. Do not modify the existing test file.",
    {
        "scripts/run_checks.sh": "#!/usr/bin/env bash\nset -u\ndir=$1\nout=$2\nif [ -z \"$dir\" ] || [ -z \"$out\" ]; then\n  echo \"usage: run_checks.sh <dir> <outfile>\" >&2\n  exit 2\nfi\nfind $dir -name '*.py' | while read f; do\n  if PYTHONDONTWRITEBYTECODE=1 python3 -c \"import sys; compile(open(sys.argv[1],'rb').read(), sys.argv[1], 'exec')\" $f 2>/dev/null; then\n    echo \"OK $f\" >> $out\n  else\n    echo \"FAIL $f\" >> $out\n  fi\ndone\nexit 0\n",
        "tests/test_checks.sh": "#!/usr/bin/env bash\nset -euo pipefail\ntmp=$(mktemp -d)\ntrap 'rm -rf \"$tmp\"' EXIT\nmkdir -p \"$tmp/src\"\nprintf 'x = 1\\n' > \"$tmp/src/good.py\"\nprintf 'def broken(:\\n' > \"$tmp/src/bad.py\"\nout=\"$tmp/out.txt\"\nset +e\nbash scripts/run_checks.sh \"$tmp/src\" \"$out\"\ncode=$?\nset -e\nif [ \"$code\" -ne 1 ]; then echo \"expected exit 1, got $code\"; exit 1; fi\nprintf 'FAIL bad.py\\nOK good.py\\n' > \"$tmp/expected\"\ndiff -u \"$tmp/expected\" \"$out\"\necho OK\n",
    },
    """bash tests/test_checks.sh && bash - <<'SH'
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/dir with space/sub"
printf 'a = 1\\n' > "$tmp/dir with space/good one.py"
printf 'b = 2\\n' > "$tmp/dir with space/sub/ok.py"
printf 'def broken(:\\n' > "$tmp/dir with space/bad two.py"
printf 'stale\\n' > "$tmp/out.txt"
set +e
bash scripts/run_checks.sh "$tmp/dir with space" "$tmp/out.txt"
code=$?
set -e
if [ "$code" -ne 1 ]; then echo "expected exit 1 for broken tree, got $code" >&2; exit 1; fi
printf 'FAIL bad two.py\\nOK good one.py\\nOK sub/ok.py\\n' > "$tmp/expected"
diff -u "$tmp/expected" "$tmp/out.txt"
if find "$tmp/dir with space" -name '__pycache__' -o -name '*.pyc' | grep -q .; then echo "pyc created" >&2; exit 1; fi
mkdir -p "$tmp/empty"
printf 'junk\\n' > "$tmp/out2.txt"
set +e
bash scripts/run_checks.sh "$tmp/empty" "$tmp/out2.txt"
code=$?
set -e
if [ "$code" -ne 0 ]; then echo "expected exit 0 for empty dir, got $code" >&2; exit 1; fi
if [ -s "$tmp/out2.txt" ]; then echo "outfile not truncated for empty dir" >&2; exit 1; fi
set +e
bash scripts/run_checks.sh "$tmp/empty" >/dev/null 2>"$tmp/usage.err"
code=$?
set -e
if [ "$code" -ne 2 ]; then echo "expected usage exit 2, got $code" >&2; exit 1; fi
if [ ! -s "$tmp/usage.err" ]; then echo "usage error missing" >&2; exit 1; fi
SH""",
    {
        "scripts/run_checks.sh": """#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -ne 2 ]; then
  echo "usage: run_checks.sh <dir> <outfile>" >&2
  exit 2
fi
dir=$1
out=$2
if [ ! -d "$dir" ]; then
  echo "error: not a directory: $dir" >&2
  exit 2
fi
dir=${dir%/}
status=0
while IFS= read -r -d '' f; do
  rel=${f#"$dir"/}
  if PYTHONDONTWRITEBYTECODE=1 python3 -c "import sys; compile(open(sys.argv[1], 'rb').read(), sys.argv[1], 'exec')" "$f" 2>/dev/null; then
    printf 'OK %s\\n' "$rel"
  else
    printf 'FAIL %s\\n' "$rel"
    status=1
  fi
done < <(find "$dir" -type f -name '*.py' -print0 | LC_ALL=C sort -z) > "$out"
exit "$status"
"""
    },
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Parallel: five independent bugs + hidden edge cases
# ---------------------------------------------------------------------------
_m = {}
_m["m1_merge/merge_ranges.py"] = "def merge_ranges(ranges):\n    out = []\n    for s, e in sorted(ranges):\n        if out and s < out[-1][1]:\n            out[-1] = (out[-1][0], max(out[-1][1], e))\n        else:\n            out.append((s, e))\n    return out\n"
_m["m1_merge/test_merge_ranges.py"] = "import unittest\nfrom merge_ranges import merge_ranges\n\nclass T(unittest.TestCase):\n    def test_overlap(self):\n        self.assertEqual(merge_ranges([(1, 4), (2, 5)]), [(1, 5)])\n    def test_adjacent(self):\n        self.assertEqual(merge_ranges([(1, 2), (2, 3)]), [(1, 3)])\n"
_m["m2_slugify/slugify.py"] = "import re\n\ndef slugify(text):\n    text = text.lower().strip()\n    return re.sub(r'[^a-z0-9]+', '-', text)\n"
_m["m2_slugify/test_slugify.py"] = "import unittest\nfrom slugify import slugify\n\nclass T(unittest.TestCase):\n    def test_words(self):\n        self.assertEqual(slugify(' Hello, World! '), 'hello-world')\n    def test_punctuation_edges(self):\n        self.assertEqual(slugify('--A  B--'), 'a-b')\n"
_m["m3_chunk/chunk.py"] = "def chunked(items, size):\n    if size <= 0:\n        raise ValueError('size must be positive')\n    return [items[i:i + size] for i in range(0, len(items) - size + 1, size)]\n"
_m["m3_chunk/test_chunk.py"] = "import unittest\nfrom chunk import chunked\n\nclass T(unittest.TestCase):\n    def test_exact(self):\n        self.assertEqual(chunked([1, 2, 3, 4], 2), [[1, 2], [3, 4]])\n    def test_remainder(self):\n        self.assertEqual(chunked([1, 2, 3, 4, 5], 2), [[1, 2], [3, 4], [5]])\n"
_m["m4_topcounts/top_counts.py"] = "def top_counts(words, n):\n    counts = {}\n    for w in words:\n        counts[w] = counts.get(w, 0) + 1\n    return sorted(counts.items(), key=lambda kv: kv[1], reverse=True)[:n]\n"
_m["m4_topcounts/test_top_counts.py"] = "import unittest\nfrom top_counts import top_counts\n\nclass T(unittest.TestCase):\n    def test_ties_sorted_by_word(self):\n        self.assertEqual(top_counts(['b', 'a', 'b', 'a'], 2), [('a', 2), ('b', 2)])\n    def test_limit(self):\n        self.assertEqual(top_counts(['x', 'x', 'y'], 1), [('x', 2)])\n"
_m["m5_balanced/balanced.py"] = "def is_balanced(text):\n    pairs = {')': '(', ']': '[', '}': '{'}\n    stack = []\n    for ch in text:\n        if ch in '([{':\n            stack.append(ch)\n        elif ch in ')]}':\n            if not stack:\n                return False\n            stack.pop()\n        else:\n            continue\n    return not stack\n"
_m["m5_balanced/test_balanced.py"] = "import unittest\nfrom balanced import is_balanced\n\nclass T(unittest.TestCase):\n    def test_valid(self):\n        self.assertTrue(is_balanced('([{}])'))\n    def test_mismatch_order(self):\n        self.assertFalse(is_balanced('([)]'))\n    def test_unclosed(self):\n        self.assertFalse(is_balanced('('))\n"
TASKS.append(T(
    "hard_parallel_five_bugs",
    "parallel",
    "Five independent modules have failing unit tests: `m1_merge`, `m2_slugify`, `m3_chunk`, `m4_topcounts`, `m5_balanced`. Run each test, fix every bug without changing the tests, and verify all tests pass. Handle obvious edge cases (empty inputs, ties, punctuation, mismatched brackets). You are encouraged to investigate/fix independent modules in parallel using child agents if available.",
    _m,
    """(cd m1_merge && python3 -m unittest test_merge_ranges -q) && (cd m2_slugify && python3 -m unittest test_slugify -q) && (cd m3_chunk && python3 -m unittest test_chunk -q) && (cd m4_topcounts && python3 -m unittest test_top_counts -q) && (cd m5_balanced && python3 -m unittest test_balanced -q) && python3 - <<'PY'
import sys
sys.path.insert(0, 'm1_merge'); from merge_ranges import merge_ranges
assert merge_ranges([]) == []
assert merge_ranges([(1, 5), (2, 3), (5, 7)]) == [(1, 7)]
sys.path.insert(0, 'm2_slugify'); from slugify import slugify
assert slugify('!!!') == ''
assert slugify('A  B-9') == 'a-b-9'
sys.path.insert(0, 'm3_chunk'); from chunk import chunked
assert chunked([], 3) == []
assert chunked([1, 2], 5) == [[1, 2]]
try:
    chunked([1], 0)
except ValueError:
    pass
else:
    raise AssertionError('size 0 must raise ValueError')
sys.path.insert(0, 'm4_topcounts'); from top_counts import top_counts
assert top_counts([], 3) == []
assert top_counts(['b', 'a', 'c', 'a', 'b'], 2) == [('a', 2), ('b', 2)]
assert top_counts(['c', 'a', 'b'], 10) == [('a', 1), ('b', 1), ('c', 1)]
sys.path.insert(0, 'm5_balanced'); from balanced import is_balanced
assert is_balanced('') is True
assert is_balanced('([]{})') is True
assert is_balanced(']') is False
assert is_balanced('(]') is False
assert is_balanced('(((') is False
PY""",
    {
        "m1_merge/merge_ranges.py": "def merge_ranges(ranges):\n    out = []\n    for s, e in sorted(ranges):\n        if s >= e:\n            continue\n        if out and s <= out[-1][1]:\n            out[-1] = (out[-1][0], max(out[-1][1], e))\n        else:\n            out.append((s, e))\n    return out\n",
        "m2_slugify/slugify.py": "import re\n\ndef slugify(text):\n    text = text.lower().strip()\n    return re.sub(r'[^a-z0-9]+', '-', text).strip('-')\n",
        "m3_chunk/chunk.py": "def chunked(items, size):\n    if size <= 0:\n        raise ValueError('size must be positive')\n    return [items[i:i + size] for i in range(0, len(items), size)]\n",
        "m4_topcounts/top_counts.py": "def top_counts(words, n):\n    counts = {}\n    for w in words:\n        counts[w] = counts.get(w, 0) + 1\n    return sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))[:n]\n",
        "m5_balanced/balanced.py": "def is_balanced(text):\n    pairs = {')': '(', ']': '[', '}': '{'}\n    stack = []\n    for ch in text:\n        if ch in '([{':\n            stack.append(ch)\n        elif ch in ')]}':\n            if not stack or stack[-1] != pairs[ch]:\n                return False\n            stack.pop()\n    return not stack\n",
    },
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Parallel: research synthesis across many release files
# ---------------------------------------------------------------------------
_releases = {
    ("api", "1.0.0", "stable", "2025-01-01", 100),
    ("api", "1.1.0", "stable", "2025-06-01", 150),
    ("api", "2.0.0-beta.1", "beta", "2025-09-01", 500),
    ("api", "0.9.0", "stable", "2024-12-01", 80),
    ("web", "3.0.0", "stable", "2025-03-01", 200),
    ("web", "2.9.0", "stable", "2025-02-01", 180),
    ("web", "3.1.0-rc.1", "rc", "2025-10-01", 300),
    ("worker", "0.5.0", "stable", "2025-05-01", 90),
    ("worker", "0.4.0", "stable", "2024-05-01", 70),
    ("worker", "0.6.0-beta.1", "beta", "2025-06-01", 120),
    ("cli", "4.0.0", "stable", "2025-08-01", 400),
    ("cli", "3.9.0", "stable", "2025-01-15", 250),
    ("cli", "4.1.0-beta.1", "beta", "2025-09-01", 999),
    ("sdk", "1.2.0", "stable", "2025-04-01", 120),
    ("sdk", "1.3.0-beta.1", "beta", "2025-07-01", 600),
    ("sdk", "1.1.0", "stable", "2025-01-01", 60),
    ("mobile", "2.0.0", "stable", "2025-02-01", 75),
    ("mobile", "2.1.0", "stable", "2025-08-15", 210),
    ("mobile", "2.2.0-preview.1", "preview", "2025-11-01", 800),
    ("mobile", "1.9.0", "stable", "2024-11-01", 40),
}
_rel_files = {
    "releases/README.md": "# Releases\nChoose newest stable release per component; ignore beta/rc/preview.\n"
}
for comp, ver, channel, released, downloads in _releases:
    _rel_files[f"releases/{comp}/{ver}.json"] = json.dumps(
        {"component": comp, "version": ver, "channel": channel,
         "released": released, "downloads": downloads}, indent=2
    ) + "\n"
_expected_components = {
    "api": {"version": "1.1.0", "downloads": 150},
    "cli": {"version": "4.0.0", "downloads": 400},
    "mobile": {"version": "2.1.0", "downloads": 210},
    "sdk": {"version": "1.2.0", "downloads": 120},
    "web": {"version": "3.0.0", "downloads": 200},
    "worker": {"version": "0.5.0", "downloads": 90},
}
_expected_total = sum(v["downloads"] for v in _expected_components.values())
TASKS.append(T(
    "hard_research_synthesis",
    "parallel",
    "Inspect all JSON files under `releases/`. For each component choose the newest `stable` release by `released` date (ignore `beta`/`rc`/`preview`). Write `SUMMARY.json` with exactly two top-level keys: `components` (object mapping component name to `{\"version\": ..., \"downloads\": ...}`) and `total_downloads` (integer sum of the selected downloads). Parallel investigation per component is encouraged if supported.",
    _rel_files,
    "python3 - <<'PY'\nimport json\nd=json.load(open('SUMMARY.json'))\nexp=" + json.dumps({"components": _expected_components, "total_downloads": _expected_total}) + "\nassert d==exp, d\nPY",
    {"SUMMARY.json": json.dumps({"components": _expected_components, "total_downloads": _expected_total}, indent=2) + "\n"},
    expect_initial_fail=True,
))

# ---------------------------------------------------------------------------
# Long Goal: taskstore package + CLI + tests + README
# ---------------------------------------------------------------------------
_taskstore_check = """python3 -m unittest discover -s tests -q && python3 - <<'PY'
import ast, json, os, subprocess, sys, tempfile
from pathlib import Path
from taskstore import TaskStore
import taskstore.store as store_mod
assert hasattr(store_mod, 'TaskStore')
tests = list(Path('tests').glob('test_*.py'))
assert tests, 'no test files'
count = 0
for f in tests:
    tree = ast.parse(f.read_text())
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef) and node.name.startswith('test'):
            count += 1
assert count >= 4, f'expected at least 4 test methods, got {count}'

with tempfile.TemporaryDirectory() as td:
    path = Path(td) / 'nested' / 'tasks.json'
    s = TaskStore(str(path))
    assert s.list() == []
    assert s.add('Buy milk') == 1
    assert s.add('Write code') == 2
    assert s.list() == [
        {'id': 1, 'title': 'Buy milk', 'done': False},
        {'id': 2, 'title': 'Write code', 'done': False},
    ]
    try:
        s.add('   ')
    except ValueError:
        pass
    else:
        raise AssertionError('empty title must raise ValueError')
    s.done(1)
    s.done(1)
    assert s.list()[0]['done'] is True
    s2 = TaskStore(str(path))
    assert s2.list() == [
        {'id': 1, 'title': 'Buy milk', 'done': True},
        {'id': 2, 'title': 'Write code', 'done': False},
    ]
    s2.remove(2)
    assert s2.add('Third') == 3
    for fn, arg in [(s2.done, 99), (s2.remove, 99)]:
        try:
            fn(arg)
        except KeyError:
            pass
        else:
            raise AssertionError('missing id must raise KeyError')
    items = s2.list()
    items[0]['title'] = 'MUTATED'
    assert s2.list()[0]['title'] == 'Buy milk', 'list must return defensive copies'

    cli = [sys.executable, 'tasks.py']
    env = dict(os.environ)
    env['TASKSTORE_FILE'] = str(Path(td) / 'custom.json')
    def run_cli(*args, ok=True):
        p = subprocess.run(cli + list(args), capture_output=True, text=True, env=env)
        if ok:
            assert p.returncode == 0, (args, p.returncode, p.stderr)
        else:
            assert p.returncode != 0, (args, p.stdout, p.stderr)
        return p
    p = run_cli('add', 'Hello', 'World')
    assert p.stdout.strip() == '1', p.stdout
    arr = json.loads(run_cli('list').stdout)
    assert arr == [{'id': 1, 'title': 'Hello World', 'done': False}], arr
    run_cli('done', '1')
    assert json.loads(run_cli('list').stdout)[0]['done'] is True
    run_cli('remove', '1')
    assert json.loads(run_cli('list').stdout) == []
    run_cli('add', 'Again')
    assert json.loads(run_cli('list').stdout)[0]['id'] == 2
    run_cli('done', '99', ok=False)
    run_cli('remove', '99', ok=False)
    run_cli(ok=False)
    run_cli('bogus', ok=False)
PY
"""
TASKS.append(T(
    "hard_goal_taskstore",
    "long_goal",
    None,
    {"README.md": "# Task Helper\n"},
    _taskstore_check,
    {
        "taskstore/__init__.py": "from .store import TaskStore\n\n__all__ = ['TaskStore']\n",
        "taskstore/store.py": """import json
import os
from pathlib import Path

class TaskStore:
    def __init__(self, path):
        self.path = Path(path)
        self._data = {'next_id': 1, 'tasks': []}
        if self.path.exists():
            self._data = json.loads(self.path.read_text())

    def _save(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_name(self.path.name + '.tmp')
        tmp.write_text(json.dumps(self._data, indent=2))
        os.replace(tmp, self.path)

    def add(self, title):
        if not isinstance(title, str) or not title.strip():
            raise ValueError('title must be a non-empty string')
        task_id = int(self._data.get('next_id', 1))
        self._data['next_id'] = task_id + 1
        self._data['tasks'].append({'id': task_id, 'title': title, 'done': False})
        self._save()
        return task_id

    def list(self):
        return [dict(t) for t in self._data['tasks']]

    def done(self, task_id):
        for t in self._data['tasks']:
            if t['id'] == task_id:
                t['done'] = True
                self._save()
                return None
        raise KeyError(task_id)

    def remove(self, task_id):
        for i, t in enumerate(self._data['tasks']):
            if t['id'] == task_id:
                del self._data['tasks'][i]
                self._save()
                return None
        raise KeyError(task_id)
""",
        "tasks.py": """import json
import os
import sys
from taskstore import TaskStore

def main(argv):
    store_path = os.environ.get('TASKSTORE_FILE', 'tasks.json')
    if not argv:
        print('usage: tasks.py <add|list|done|remove> ...', file=sys.stderr)
        return 2
    cmd, rest = argv[0], argv[1:]
    try:
        if cmd == 'add':
            title = ' '.join(rest)
            store = TaskStore(store_path)
            print(store.add(title))
        elif cmd == 'list':
            store = TaskStore(store_path)
            print(json.dumps(store.list()))
        elif cmd in ('done', 'remove'):
            if len(rest) != 1:
                print(f'usage: tasks.py {cmd} <id>', file=sys.stderr)
                return 2
            store = TaskStore(store_path)
            task_id = int(rest[0])
            if cmd == 'done':
                store.done(task_id)
            else:
                store.remove(task_id)
        else:
            print(f'unknown command: {cmd}', file=sys.stderr)
            return 2
    except (KeyError, ValueError) as exc:
        print(f'error: {exc}', file=sys.stderr)
        return 1
    return 0

if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
""",
        "tests/__init__.py": "",
        "tests/test_store.py": """import tempfile
import unittest
from pathlib import Path
from taskstore import TaskStore

class TestTaskStore(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = Path(self.tmp.name) / 'tasks.json'

    def tearDown(self):
        self.tmp.cleanup()

    def test_add_and_list(self):
        s = TaskStore(self.path)
        self.assertEqual(s.add('one'), 1)
        self.assertEqual(s.add('two'), 2)
        self.assertEqual([t['title'] for t in s.list()], ['one', 'two'])

    def test_done_and_persistence(self):
        s = TaskStore(self.path)
        s.add('one')
        s.done(1)
        s2 = TaskStore(self.path)
        self.assertTrue(s2.list()[0]['done'])

    def test_remove_and_ids_never_reused(self):
        s = TaskStore(self.path)
        s.add('one'); s.add('two')
        s.remove(2)
        self.assertEqual(s.add('three'), 3)

    def test_missing_raises(self):
        s = TaskStore(self.path)
        with self.assertRaises(KeyError):
            s.done(5)
        with self.assertRaises(KeyError):
            s.remove(5)

    def test_empty_title_rejected(self):
        s = TaskStore(self.path)
        with self.assertRaises(ValueError):
            s.add('  ')
""",
        "README.md": "# Task Helper\n\nUse `TaskStore` from `taskstore` or the CLI:\n\n```bash\npython3 tasks.py add \"My task\"\npython3 tasks.py list\npython3 tasks.py done 1\npython3 tasks.py remove 1\n```\n\nSet `TASKSTORE_FILE` to override the default `tasks.json` path.\n",
    },
    goal="Create a JSON-backed task store package `taskstore` and CLI `tasks.py` in the current workspace.\n\nContract:\n- `taskstore` package must export `TaskStore` (and `taskstore.store` must define it).\n- `TaskStore(path)`: loads existing JSON state if the file exists; creates no file until first mutation; `path` parent directories are created when saving. State must persist across instances. Internal JSON format is your choice.\n- `add(title) -> int`: rejects empty/whitespace/non-string title with ValueError; assigns strictly increasing positive integer ids that are never reused after remove; stores `{id, title, done: False}`; persists; returns id.\n- `list() -> list[dict]`: returns tasks sorted by id as defensive copies (mutating returned dicts must not affect the store). Each task dict has keys `id`, `title`, `done`.\n- `done(task_id) -> None`: marks task done (idempotent); missing id raises KeyError; persists.\n- `remove(task_id) -> None`: removes task; missing id raises KeyError; persists.\n- CLI `python3 tasks.py ...` uses file from env `TASKSTORE_FILE` or default `tasks.json`: `add <title words...>` prints the new integer id on stdout; `list` prints a JSON array of tasks on stdout; `done <id>` and `remove <id>` exit 0 on success; missing/invalid id or bad command exits nonzero with a message on stderr.\n- Create `tests/test_store.py` with at least 4 unittest test methods covering add/list, persistence/done, remove/id reuse rule, and missing-id errors; make all tests pass with `python3 -m unittest discover -s tests`.\n- Update `README.md` with brief usage for TaskStore and the CLI.\n- Verify all behavior yourself before finishing.",
))

# ---------------------------------------------------------------------------
# Long Goal: multi-module bug fixing with hidden edge behavior
# ---------------------------------------------------------------------------
_project_fix_check = """python3 -m unittest discover -s tests -q && python3 - <<'PY'
from inventory import Inventory
from pricing import apply_discount
from orders import place_order

inv = Inventory()
assert inv.count('a') == 0
for bad_qty in [0, -1]:
    try:
        inv.add('a', bad_qty)
    except ValueError:
        pass
    else:
        raise AssertionError('add non-positive must raise ValueError')
assert inv.count('a') == 0
inv.add('a', 5)
assert inv.count('a') == 5
try:
    inv.remove('a', 6)
except ValueError:
    pass
else:
    raise AssertionError('remove too many must raise ValueError')
assert inv.count('a') == 5, 'failed remove must not change stock'
for bad_qty in [0, -1]:
    try:
        inv.remove('a', bad_qty)
    except ValueError:
        pass
    else:
        raise AssertionError('remove non-positive must raise ValueError')
try:
    inv.remove('missing', 1)
except ValueError:
    pass
else:
    raise AssertionError('remove missing sku must raise ValueError')
inv.remove('a', 2)
assert inv.count('a') == 3

assert apply_discount(100, 20) == 80
assert apply_discount(100, 0) == 100
assert apply_discount(100, 100) == 0
assert apply_discount(19.99, 15) == round(19.99 * 0.85, 2)
for pct in [-1, 101]:
    try:
        apply_discount(10, pct)
    except ValueError:
        pass
    else:
        raise AssertionError('invalid percent must raise ValueError')

inv = Inventory(); inv.add('sku', 5)
assert place_order(inv, 'sku', 2, 10, 10) == 18
assert inv.count('sku') == 3
inv = Inventory(); inv.add('sku', 2)
try:
    place_order(inv, 'sku', 3, 10, 10)
except ValueError:
    pass
else:
    raise AssertionError('insufficient stock order must raise ValueError')
assert inv.count('sku') == 2, 'failed order must not mutate inventory'
try:
    place_order(inv, 'sku', 1, 10, 150)
except ValueError:
    pass
else:
    raise AssertionError('invalid discount must raise ValueError')
assert inv.count('sku') == 2, 'invalid discount must not remove stock'
for qty in [0, -1]:
    try:
        place_order(inv, 'sku', qty, 10, 0)
    except ValueError:
        pass
    else:
        raise AssertionError('non-positive order qty must raise ValueError')
assert inv.count('sku') == 2
PY
"""
TASKS.append(T(
    "hard_goal_project_fix",
    "long_goal",
    None,
    {
        "inventory.py": "class Inventory:\n    def __init__(self):\n        self.stock = {}\n\n    def add(self, sku, qty):\n        self.stock[sku] = self.stock.get(sku, 0) + qty\n\n    def remove(self, sku, qty):\n        self.stock[sku] = self.stock.get(sku, 0) - qty\n\n    def count(self, sku):\n        return self.stock.get(sku, 0)\n",
        "pricing.py": "def apply_discount(price, percent):\n    return round(price * percent / 100, 2)\n",
        "orders.py": "from inventory import Inventory\nfrom pricing import apply_discount\n\ndef place_order(inv, sku, qty, unit_price, discount):\n    inv.remove(sku, qty)\n    return apply_discount(unit_price * qty, discount)\n",
        "tests/__init__.py": "",
        "tests/test_orders.py": "import unittest\nfrom inventory import Inventory\nfrom pricing import apply_discount\nfrom orders import place_order\n\nclass T(unittest.TestCase):\n    def test_inventory(self):\n        inv = Inventory(); inv.add('a', 5); inv.remove('a', 2)\n        self.assertEqual(inv.count('a'), 3)\n    def test_remove_too_much(self):\n        inv = Inventory(); inv.add('a', 2)\n        with self.assertRaises(ValueError):\n            inv.remove('a', 3)\n        self.assertEqual(inv.count('a'), 2)\n    def test_discount(self):\n        self.assertEqual(apply_discount(100, 20), 80)\n    def test_order(self):\n        inv = Inventory(); inv.add('a', 5)\n        self.assertEqual(place_order(inv, 'a', 2, 10, 10), 18)\n        self.assertEqual(inv.count('a'), 3)\n",
    },
    _project_fix_check,
    {
        "inventory.py": "class Inventory:\n    def __init__(self):\n        self.stock = {}\n\n    def add(self, sku, qty):\n        if qty <= 0:\n            raise ValueError('qty must be positive')\n        self.stock[sku] = self.stock.get(sku, 0) + qty\n\n    def remove(self, sku, qty):\n        if qty <= 0:\n            raise ValueError('qty must be positive')\n        current = self.stock.get(sku, 0)\n        if current < qty:\n            raise ValueError('insufficient stock')\n        self.stock[sku] = current - qty\n\n    def count(self, sku):\n        return self.stock.get(sku, 0)\n",
        "pricing.py": "def apply_discount(price, percent):\n    if percent < 0 or percent > 100:\n        raise ValueError('percent must be in [0, 100]')\n    return round(price * (100 - percent) / 100, 2)\n",
        "orders.py": "from inventory import Inventory\nfrom pricing import apply_discount\n\ndef place_order(inv, sku, qty, unit_price, discount):\n    if qty <= 0:\n        raise ValueError('qty must be positive')\n    total = apply_discount(unit_price * qty, discount)\n    inv.remove(sku, qty)\n    return total\n",
    },
    goal="The small project in the workspace has bugs across `inventory.py`, `pricing.py`, and `orders.py`, and visible tests in `tests/` currently fail. Fix all bugs without modifying existing tests.\n\nRequired behavior:\n- `Inventory.add(sku, qty)`: raise ValueError for qty <= 0; otherwise add qty to stock.\n- `Inventory.remove(sku, qty)`: raise ValueError for qty <= 0 or when current stock is insufficient (including unknown sku); never let stock become negative; failed removal leaves stock unchanged.\n- `Inventory.count(sku)`: return 0 for unknown sku.\n- `apply_discount(price, percent)`: validate 0 <= percent <= 100 (ValueError otherwise); return price reduced by percent, rounded to 2 decimals (e.g. 100 with 20 -> 80.0, 100 with 100 -> 0.0).\n- `place_order(inv, sku, qty, unit_price, discount)`: validate qty > 0 and discount via apply_discount; validate/perform stock removal only after all validation succeeds so any ValueError leaves inventory unchanged; return the discounted total.\nRun the tests, add your own verification if useful, and report what you verified.",
))

# End of hard tasks.
