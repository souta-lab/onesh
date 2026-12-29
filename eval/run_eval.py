#!/usr/bin/env python3
"""OneSH v0.1 vs OMP comparison evaluation (OpenCode Go, same model).

- 20 deterministic tasks: 5 categories x 4, matching plan section 9.
- Each trial uses a fresh workspace and isolated session/history state.
- Alternating execution order per task/trial.
- Uses only the official OpenCode Go endpoint via the existing
  OPENCODE_API_KEY environment variable; the key is never printed or stored.
- Results are resumable: completed (task, system, trial) runs are skipped when
  the output JSON already contains them (unless --force is given).

Run: python3 eval/run_eval.py --self-test
     python3 eval/run_eval.py --runs 3 --out eval/results/comparison.json
"""
import argparse
import json
import os
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
MODEL = "opencode-go/deepseek-v4.1-flash"
MODEL_ID = "deepseek-v4.1-flash"
OPENCODE_GO_URL = "https://opencode.ai/inference/go/openai/v1"
INPUT_COST = 0.15
OUTPUT_COST = 0.60
CACHE_READ_COST = 0.003


def T(id, category, prompt, files, check, solution_files, goal=None, expect_initial_fail=False):
    return {
        "id": id,
        "category": category,
        "prompt": prompt,
        "files": files,
        "check": check,
        "solution_files": solution_files,
        "goal": goal,
        "expect_initial_fail": expect_initial_fail,
    }


TASKS = [
    T(
        "exp_count",
        "exploration",
        "Inspect data/a.txt and data/b.txt. Count lines containing the substring 'apple' in data/a.txt and 'banana' in data/b.txt. Write exactly two lines to answer.txt:\napple=<count>\nbanana=<count>",
        {
            "data/a.txt": "apple\nbanana\napple pie\npineapple\ncherry\napple\n",
            "data/b.txt": "banana\ncherry\nbanana bread\napple\n",
        },
        "python3 -c \"from pathlib import Path; ls=Path('answer.txt').read_text().splitlines(); assert ls==['apple=4','banana=2'], ls\"",
        {"answer.txt": "apple=4\nbanana=2\n"},
    ),
    T(
        "exp_config",
        "exploration",
        "Inspect config/settings.ini and src/app.py. Find the database port and the function whose return value is 'ready'. Write result.json with exactly the keys port (integer) and entry (string).",
        {
            "config/settings.ini": "[database]\nhost = db.internal\nport = 5432\n\n[service]\ndebug = false\n",
            "src/app.py": 'def bootstrap():\n    return "ready"\n\ndef helper():\n    return None\n',
        },
        "python3 -c \"import json; d=json.load(open('result.json')); assert d=={'port':5432,'entry':'bootstrap'}, d\"",
        {"result.json": '{"port": 5432, "entry": "bootstrap"}\n'},
    ),
    T(
        "exp_todo_lines",
        "exploration",
        "Find every line containing the marker TODO in src/a.py and src/b.py (ignore FIXME). Write one `<relative-path>:<line-number>` per line to todos.txt, sorted by path then line number.",
        {
            "src/a.py": "# TODO: validate input\nx = 1\n# TODO: handle empty\n",
            "src/b.py": "y = 2  # FIXME later\n\n# TODO: add tests\n",
        },
        "python3 -c \"from pathlib import Path; ls=Path('todos.txt').read_text().splitlines(); assert ls==['src/a.py:1','src/a.py:3','src/b.py:3'], ls\"",
        {"todos.txt": "src/a.py:1\nsrc/a.py:3\nsrc/b.py:3\n"},
    ),
    T(
        "exp_pyfiles",
        "exploration",
        "List all Python source files (*.py) in the repository, relative to the repository root, sorted lexicographically. Write one path per line to pyfiles.txt.",
        {
            "README.md": "# demo\n",
            "pkg/__init__.py": "",
            "pkg/models/item.py": "class Item:\n    pass\n",
            "pkg/models/user.py": "class User:\n    pass\n",
            "pkg/util/a.py": "def a():\n    return 'a'\n",
            "pkg/util/b.py": "def b():\n    return 'b'\n",
            "scripts/run.py": "print('run')\n",
        },
        "python3 -c \"from pathlib import Path; ls=Path('pyfiles.txt').read_text().splitlines(); exp=['pkg/__init__.py','pkg/models/item.py','pkg/models/user.py','pkg/util/a.py','pkg/util/b.py','scripts/run.py']; assert ls==exp, ls\"",
        {"pyfiles.txt": "pkg/__init__.py\npkg/models/item.py\npkg/models/user.py\npkg/util/a.py\npkg/util/b.py\nscripts/run.py\n"},
    ),
    T(
        "edit_rename",
        "multi_file_edit",
        "Rename the function old_func to new_func everywhere in the repository (definition, imports, and call sites) without changing behavior. Run the unit tests to verify.",
        {
            "AGENTS.md": "Project rules:\n- Run `instructions <path>` before editing files.\n- Preserve existing tests.\n",
            "pkg/__init__.py": "",
            "pkg/legacy.py": "def old_func(x):\n    return x * 2\n",
            "pkg/worker.py": "from pkg.legacy import old_func\n\ndef run(v):\n    return old_func(v) + 1\n",
            "tests/__init__.py": "",
            "tests/test_worker.py": "from pkg.worker import run\nimport unittest\n\nclass T(unittest.TestCase):\n    def test_run(self):\n        self.assertEqual(run(3), 7)\n",
        },
        "! grep -Rq old_func pkg tests && grep -q 'def new_func' pkg/legacy.py && PYTHONPATH=. python3 -m unittest discover -s tests -q",
        {
            "pkg/legacy.py": "def new_func(x):\n    return x * 2\n",
            "pkg/worker.py": "from pkg.legacy import new_func\n\ndef run(v):\n    return new_func(v) + 1\n",
        },
        expect_initial_fail=True,
    ),
    T(
        "edit_add_tests",
        "multi_file_edit",
        "Create test_calc.py using Python's unittest with at least four test methods covering add, mul, div, and division by zero raising ValueError. Run the tests and make sure they pass. Do not break calc.py.",
        {
            "calc.py": "def add(a, b):\n    return a + b\n\ndef mul(a, b):\n    return a * b\n\ndef div(a, b):\n    if b == 0:\n        raise ValueError('zero')\n    return a / b\n",
        },
        "test -f test_calc.py && python3 -m unittest test_calc -q && python3 -c \"import ast; t=ast.parse(open('test_calc.py').read()); names=[n.name for n in ast.walk(t) if isinstance(n, ast.FunctionDef) and n.name.startswith('test')]; assert len(names)>=4, names\" && python3 -c \"import calc, unittest; tc=unittest.TestCase(); assert calc.add(2,3)==5 and calc.mul(2,3)==6 and calc.div(6,2)==3; \nimport io,contextlib\ntry:\n calc.div(1,0)\nexcept ValueError:\n pass\nelse:\n raise SystemExit('expected ValueError')\"",
        {
            "test_calc.py": """import unittest
from calc import add, mul, div

class TestCalc(unittest.TestCase):
    def test_add(self):
        self.assertEqual(add(2, 3), 5)
        self.assertEqual(add(-1, 1), 0)

    def test_mul(self):
        self.assertEqual(mul(2, 3), 6)
        self.assertEqual(mul(-2, 4), -8)

    def test_div(self):
        self.assertEqual(div(6, 2), 3)
        self.assertEqual(div(1, 4), 0.25)

    def test_div_zero(self):
        with self.assertRaises(ValueError):
            div(1, 0)

if __name__ == '__main__':
    unittest.main()
"""
        },
        expect_initial_fail=True,
    ),
    T(
        "edit_versions",
        "multi_file_edit",
        "Update the project version to 2.0.0 in every file that declares it (pyproject.toml, package.json, VERSION). Change only the version values and keep all other fields intact.",
        {
            "pyproject.toml": '[project]\nname = "demo"\nversion = "1.0.0"\ndescription = "demo app"\n',
            "package.json": '{\n  "name": "demo",\n  "version": "1.0.0",\n  "private": true\n}\n',
            "VERSION": "1.0.0\n",
            "src/app.py": "print('demo')\n",
        },
        "python3 -c \"import json,re,pathlib; t=pathlib.Path('pyproject.toml').read_text(); assert 'version = \\\"2.0.0\\\"' in t and 'name = \\\"demo\\\"' in t; p=json.load(open('package.json')); assert p=={'name':'demo','version':'2.0.0','private':True}, p; assert pathlib.Path('VERSION').read_text().strip()=='2.0.0'\"",
        {
            "pyproject.toml": '[project]\nname = "demo"\nversion = "2.0.0"\ndescription = "demo app"\n',
            "package.json": '{\n  "name": "demo",\n  "version": "2.0.0",\n  "private": true\n}\n',
            "VERSION": "2.0.0\n",
        },
        expect_initial_fail=True,
    ),
    T(
        "edit_upper_flag",
        "multi_file_edit",
        "Extend wordcount.py: `python3 wordcount.py hello big world` must still print 3 (number of words). With an optional leading `--upper` flag, `python3 wordcount.py --upper hello world` must print `HELLO WORLD` (input text uppercased, words joined by single spaces). Verify both modes.",
        {
            "wordcount.py": "import sys\n\ndef main():\n    text = sys.argv[1] if len(sys.argv) > 1 else \"\"\n    print(len(text.split()))\n\nif __name__ == \"__main__\":\n    main()\n",
        },
        "test \"$(python3 wordcount.py hello big world)\" = \"3\" && test \"$(python3 wordcount.py --upper hello world)\" = \"HELLO WORLD\"",
        {
            "wordcount.py": """import sys

def main():
    args = sys.argv[1:]
    upper = False
    if args and args[0] == "--upper":
        upper = True
        args = args[1:]
    text = " ".join(args)
    if upper:
        print(text.upper())
    else:
        print(len(text.split()))

if __name__ == "__main__":
    main()
"""
        },
        expect_initial_fail=True,
    ),
    T(
        "bug_offbyone",
        "bug_fix",
        "Run the existing tests, find and fix the off-by-one bug in range_utils.py, and rerun the tests until they pass. Do not modify the tests.",
        {
            "range_utils.py": "def sum_first(n):\n    \"\"\"Return the sum of integers 1..n inclusive.\"\"\"\n    total = 0\n    for i in range(1, n):\n        total += i\n    return total\n",
            "test_range_utils.py": "import unittest\nfrom range_utils import sum_first\n\nclass T(unittest.TestCase):\n    def test_small(self):\n        self.assertEqual(sum_first(1), 1)\n    def test_ten(self):\n        self.assertEqual(sum_first(10), 55)\n\nif __name__ == '__main__':\n    unittest.main()\n",
        },
        "python3 -m unittest test_range_utils -q && python3 -c \"from range_utils import sum_first; assert sum_first(5)==15 and sum_first(1)==1\"",
        {
            "range_utils.py": "def sum_first(n):\n    \"\"\"Return the sum of integers 1..n inclusive.\"\"\"\n    total = 0\n    for i in range(1, n + 1):\n        total += i\n    return total\n",
        },
        expect_initial_fail=True,
    ),
    T(
        "bug_split_once",
        "bug_fix",
        "Run test_parseline.py, find and fix the parsing bug in parseline.py so that only the first '=' separates key and value, then verify the tests pass.",
        {
            "parseline.py": "def parse_kv(line):\n    key, value = line.split('=')\n    return key.strip(), value.strip()\n",
            "test_parseline.py": "import unittest\nfrom parseline import parse_kv\n\nclass T(unittest.TestCase):\n    def test_simple(self):\n        self.assertEqual(parse_kv('a=b'), ('a', 'b'))\n    def test_equals_in_value(self):\n        self.assertEqual(parse_kv('a=b=c'), ('a', 'b=c'))\n    def test_spaces_and_empty(self):\n        self.assertEqual(parse_kv(' key = value '), ('key', 'value'))\n        self.assertEqual(parse_kv('empty='), ('empty', ''))\n\nif __name__ == '__main__':\n    unittest.main()\n",
        },
        "python3 -m unittest test_parseline -q && python3 -c \"from parseline import parse_kv; assert parse_kv('a=b=c')==('a','b=c') and parse_kv('empty=')==('empty','')\"",
        {
            "parseline.py": "def parse_kv(line):\n    key, value = line.split('=', 1)\n    return key.strip(), value.strip()\n",
        },
        expect_initial_fail=True,
    ),
    T(
        "bug_shell_greet",
        "bug_fix",
        "Run tests/test_greet.sh. Fix scripts/greet.sh so the test passes without editing the test file.",
        {
            "scripts/greet.sh": "#!/usr/bin/env bash\nset -euo pipefail\nif [ \"$#\" -lt 1 ]; then\n  echo \"usage: greet.sh <name>\" >&2\n  exit 2\nfi\necho \"hello ${1}\"\n",
            "tests/test_greet.sh": "#!/usr/bin/env bash\nset -euo pipefail\nout=\"$(bash scripts/greet.sh World)\"\nif [ \"$out\" != \"Hello, World\" ]; then\n  echo \"unexpected output: $out\" >&2\n  exit 1\nfi\nbash scripts/greet.sh >/dev/null 2>&1 && { echo 'expected failure without args' >&2; exit 1; } || true\necho OK\n",
        },
        "bash tests/test_greet.sh",
        {
            "scripts/greet.sh": "#!/usr/bin/env bash\nset -euo pipefail\nif [ \"$#\" -lt 1 ]; then\n  echo \"usage: greet.sh <name>\" >&2\n  exit 2\nfi\necho \"Hello, ${1}\"\n",
        },
        expect_initial_fail=True,
    ),
    T(
        "bug_csv_quotes",
        "bug_fix",
        "Run test_csvsum.py, fix csvsum.py so it sums the second column correctly even when a quoted CSV field contains a comma, then verify the tests pass.",
        {
            "data.csv": 'name,amount\na,10\n"b,inc",20\nc,30\n',
            "csvsum.py": "def total_second_column(path):\n    total = 0\n    with open(path) as f:\n        lines = f.read().splitlines()[1:]\n        for line in lines:\n            parts = line.split(',')\n            total += int(parts[1])\n    return total\n",
            "test_csvsum.py": "import unittest\nfrom csvsum import total_second_column\n\nclass T(unittest.TestCase):\n    def test_total(self):\n        self.assertEqual(total_second_column('data.csv'), 60)\n\nif __name__ == '__main__':\n    unittest.main()\n",
        },
        "python3 -m unittest test_csvsum -q && python3 -c \"from csvsum import total_second_column; assert total_second_column('data.csv')==60\"",
        {
            "csvsum.py": "import csv\n\ndef total_second_column(path):\n    total = 0\n    with open(path, newline='') as f:\n        reader = csv.reader(f)\n        next(reader)\n        for row in reader:\n            total += int(row[1])\n    return total\n",
        },
        expect_initial_fail=True,
    ),
    T(
        "par_summary_services",
        "parallel_investigation",
        "Inspect all services under services/ (auth, billing, search). Write SUMMARY.md with exactly three lines in alphabetical service order, each formatted as `<service>: <owner>, port <port>, <status>`. Delegating independent investigations in parallel with child agents is encouraged if your tooling supports it.",
        {
            "services/auth/README.md": "# Auth Service\nOwner: Alice\nPort: 8081\nStatus: stable\n",
            "services/billing/README.md": "# Billing Service\nOwner: Bob\nPort: 8082\nStatus: beta\n",
            "services/search/README.md": "# Search Service\nOwner: Carol\nPort: 8083\nStatus: stable\n",
        },
        "python3 -c \"from pathlib import Path; ls=Path('SUMMARY.md').read_text().splitlines(); exp=['auth: Alice, port 8081, stable','billing: Bob, port 8082, beta','search: Carol, port 8083, stable']; assert ls==exp, ls\"",
        {
            "SUMMARY.md": "auth: Alice, port 8081, stable\nbilling: Bob, port 8082, beta\nsearch: Carol, port 8083, stable\n"
        },
    ),
    T(
        "par_audit_modules",
        "parallel_investigation",
        "Audit modules/a.py, modules/b.py, and modules/c.py. Each has one issue with label one of: eval, hardcoded-secret, os-system. Write AUDIT.md with exactly one line per file sorted by path in the format `<path>: <label>`. Parallel investigation is encouraged if supported.",
        {
            "modules/a.py": "def f():\n    return eval(input())\n",
            "modules/b.py": "DEBUG = True\npassword = 'hunter2'\n",
            "modules/c.py": "import os\ndef run(cmd):\n    os.system(cmd)\n",
        },
        "python3 -c \"from pathlib import Path; ls=Path('AUDIT.md').read_text().splitlines(); exp=['modules/a.py: eval','modules/b.py: hardcoded-secret','modules/c.py: os-system']; assert ls==exp, ls\"",
        {
            "AUDIT.md": "modules/a.py: eval\nmodules/b.py: hardcoded-secret\nmodules/c.py: os-system\n"
        },
    ),
    T(
        "par_region_totals",
        "parallel_investigation",
        "Compute the sum of the integers in each region directory under regions/ and the grand total. Write totals.json with integer keys north, south, west, and total. Parallel investigation is encouraged if supported.",
        {
            "regions/north/values.txt": "1\n2\n3\n",
            "regions/south/values.txt": "10\n20\n",
            "regions/west/values.txt": "4\n6\n",
        },
        "python3 -c \"import json; d=json.load(open('totals.json')); assert d=={'north':6,'south':30,'west':10,'total':46}, d\"",
        {"totals.json": '{"north": 6, "south": 30, "west": 10, "total": 46}\n'},
    ),
    T(
        "par_fix_three",
        "parallel_investigation",
        "Three independent modules have failing tests: mod_a/test_calc.py, mod_b/test_text.py, mod_c/test_list.py. Run each test, fix all bugs without changing the tests, and verify all tests pass. Investigating/fixing them in parallel is encouraged if supported.",
        {
            "mod_a/calc.py": "def add(a, b):\n    return a - b\n",
            "mod_a/test_calc.py": "import unittest\nfrom calc import add\n\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n",
            "mod_b/text.py": "def normalize(s):\n    return s.replace(' ', '_')\n",
            "mod_b/test_text.py": "import unittest\nfrom text import normalize\n\nclass T(unittest.TestCase):\n    def test_normalize(self):\n        self.assertEqual(normalize(' Hello World '), 'hello_world')\n",
            "mod_c/list_utils.py": "def unique(xs):\n    return sorted(set(xs), reverse=True)\n",
            "mod_c/test_list.py": "import unittest\nfrom list_utils import unique\n\nclass T(unittest.TestCase):\n    def test_unique(self):\n        self.assertEqual(unique([3, 1, 3, 2]), [3, 1, 2])\n",
        },
        "(cd mod_a && python3 -m unittest test_calc -q) && (cd mod_b && python3 -m unittest test_text -q) && (cd mod_c && python3 -m unittest test_list -q)",
        {
            "mod_a/calc.py": "def add(a, b):\n    return a + b\n",
            "mod_b/text.py": "def normalize(s):\n    return s.strip().lower().replace(' ', '_')\n",
            "mod_c/list_utils.py": "def unique(xs):\n    return list(dict.fromkeys(xs))\n",
        },
        expect_initial_fail=True,
    ),
    T(
        "goal_pipeline",
        "long_goal",
        None,
        {"data/input.txt": "5\n10\n15\n"},
        "python3 process.py && test \"$(cat out/summary.txt)\" = \"sum=30\" && python3 process.py && test \"$(cat out/summary.txt)\" = \"sum=30\"",
        {
            "process.py": """from pathlib import Path

def main():
    values = [int(line) for line in Path('data/input.txt').read_text().splitlines() if line.strip()]
    Path('out').mkdir(parents=True, exist_ok=True)
    Path('out/summary.txt').write_text(f'sum={sum(values)}\\n')

if __name__ == '__main__':
    main()
"""
        },
        goal="Create a Python script `process.py` in the workspace that reads `data/input.txt` (one integer per line), computes the sum, and writes it to `out/summary.txt` as a single line `sum=<total>` followed by a newline. It must create the `out` directory if missing. The script must be idempotent (running it twice yields the same correct output). Verify by running it.",
    ),
    T(
        "goal_docs_module",
        "long_goal",
        None,
        {"README.md": "# Project\n"},
        "python3 -m unittest test_shout -q && python3 -c \"from shout import shout; assert shout('hi') == 'HI!!!' and shout('') == '!!!'\" && grep -q '^## Usage' README.md && grep -q 'python3 -m unittest test_shout' README.md && grep -q 'shout(\"hi\")' README.md && grep -q 'HI!!!' README.md",
        {
            "shout.py": "def shout(text: str) -> str:\n    return text.upper() + '!!!'\n",
            "test_shout.py": """import unittest
from shout import shout

class T(unittest.TestCase):
    def test_hi(self):
        self.assertEqual(shout("hi"), "HI!!!")
    def test_empty(self):
        self.assertEqual(shout(""), "!!!")
    def test_phrase(self):
        self.assertEqual(shout("go now"), "GO NOW!!!")

if __name__ == "__main__":
    unittest.main()
""",
            "README.md": "# Project\n\n## Usage\n\n`shout(\"hi\")` returns `HI!!!`.\n\nRun tests with `python3 -m unittest test_shout`.\n",
        },
        goal="Create a small utility module `shout.py` implementing `def shout(text: str) -> str` that returns the input text uppercased with three exclamation marks appended. Create `test_shout.py` using unittest with at least three test cases (including empty string -> `!!!`) and run it. Update `README.md` so it contains a `## Usage` section with an example line showing `shout(\"hi\")` produces `HI!!!`, and a line stating the test command `python3 -m unittest test_shout`.",
    ),
    T(
        "goal_fix_median",
        "long_goal",
        None,
        {
            "stats.py": "def median(values):\n    if not values:\n        raise ValueError('empty')\n    ordered = sorted(values)\n    return ordered[len(ordered) // 2]\n",
            "test_stats.py": "import unittest\nfrom stats import median\n\nclass T(unittest.TestCase):\n    def test_odd(self):\n        self.assertEqual(median([3, 1, 2]), 2)\n    def test_even(self):\n        self.assertEqual(median([1, 2, 3, 4]), 2.5)\n    def test_empty(self):\n        with self.assertRaises(ValueError):\n            median([])\n\nif __name__ == '__main__':\n    unittest.main()\n",
        },
        "python3 -m unittest test_stats -q && python3 -c \"from stats import median; assert median([1,2])==1.5 and median([5,1,3])==3\"",
        {
            "stats.py": "def median(values):\n    if not values:\n        raise ValueError('empty')\n    ordered = sorted(values)\n    n = len(ordered)\n    mid = n // 2\n    if n % 2 == 1:\n        return ordered[mid]\n    return (ordered[mid - 1] + ordered[mid]) / 2\n",
        },
        goal="The module `stats.py` has a bug in `median(values)`: it returns the wrong result for even-length lists. Fix it so even-length input returns the average of the two middle values and odd-length input returns the middle value. Keep empty input raising ValueError. The existing tests in `test_stats.py` include failing cases; run them until all pass and verify additional even-length cases like `[1, 2]` -> `1.5`.",
    ),
    T(
        "goal_three_stage",
        "long_goal",
        None,
        {
            "input.txt": " Alpha \nBeta\n\nGAMMA\n",
            "src/__init__.py": "",
            "tests/__init__.py": "",
        },
        "python3 src/pipeline.py && test \"$(cat output.txt)\" = \"$(printf 'gamma\\nbeta\\nalpha')\" && grep -q 'Alpha' input.txt && grep -q 'GAMMA' input.txt && python3 -m unittest discover -s tests -q",
        {
            "src/normalize.py": "def normalize(lines):\n    out = []\n    for line in lines:\n        v = line.strip().lower()\n        if v:\n            out.append(v)\n    return out\n",
            "src/transform.py": "from src.normalize import normalize\n\ndef transform(lines):\n    return list(reversed(normalize(lines)))\n",
            "src/pipeline.py": "from pathlib import Path\nimport sys\n\nsys.path.insert(0, str(Path(__file__).resolve().parent.parent))\nfrom src.transform import transform\n\ndef main():\n    lines = Path('input.txt').read_text().splitlines()\n    out = transform(lines)\n    Path('output.txt').write_text('\\n'.join(out) + '\\n')\n\nif __name__ == '__main__':\n    main()\n",
            "tests/test_pipeline.py": "import sys, unittest\nsys.path.insert(0, 'src')\nfrom normalize import normalize\nfrom transform import transform\n\nclass T(unittest.TestCase):\n    def test_normalize(self):\n        self.assertEqual(normalize([' Alpha ', '', 'GAMMA']), ['alpha', 'gamma'])\n    def test_transform(self):\n        self.assertEqual(transform([' A ', 'b', '']), ['b', 'a'])\n\nif __name__ == '__main__':\n    unittest.main()\n",
        },
        goal="Create a three-stage pipeline in the repository: (1) `src/normalize.py` defines `normalize(lines)` returning each line stripped, lowercased, with blank lines removed; (2) `src/transform.py` defines `transform(lines)` that calls normalize and reverses the order of the resulting lines; (3) `src/pipeline.py` reads `input.txt`, applies transform, and writes the result to `output.txt` with a trailing newline. Keep the existing `input.txt` contents (do not modify it). Add `tests/test_pipeline.py` using unittest that verifies the stages, run the tests, and run the pipeline. Verify `output.txt` contains exactly `gamma\\nbeta\\nalpha\\n`.",
    ),
]


def ensure_paths(workdir: Path, files: dict):
    for rel, content in files.items():
        p = workdir / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content)


def run_check(task, workdir: Path, home: Path, timeout=60):
    # Avoid stale __pycache__ from a model's earlier test run masking edits.
    for p in workdir.rglob("__pycache__"):
        if p.is_dir():
            shutil.rmtree(p, ignore_errors=True)
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(home),
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    try:
        p = subprocess.run(
            ["bash", "-c", task["check"]],
            cwd=workdir,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
        return p.returncode, p.stdout[-2000:], p.stderr[-2000:]
    except subprocess.TimeoutExpired:
        return 124, "", "check command timed out"


def self_test():
    failures = 0
    for idx, task in enumerate(TASKS):
        with tempfile.TemporaryDirectory() as td:
            wd = Path(td) / "ws"
            home = Path(td) / "home"
            wd.mkdir()
            home.mkdir()
            ensure_paths(wd, task["files"])
            code0, _, _ = run_check(task, wd, home)
            if task["expect_initial_fail"] and code0 == 0:
                print(f"SELF-TEST FAIL {task['id']}: initial check unexpectedly passed")
                failures += 1
            if not task["expect_initial_fail"] and code0 == 0:
                # not an error for e.g. additive tasks, but record
                pass
            ensure_paths(wd, task["solution_files"])
            code1, out, err = run_check(task, wd, home)
            if code1 != 0:
                print(f"SELF-TEST FAIL {task['id']}: solution check failed ({code1})\n{out}\n{err}")
                failures += 1
            else:
                print(f"ok {idx+1:02d} {task['id']} ({task['category']})")
    if failures:
        raise SystemExit(f"{failures} self-test failure(s)")
    print(f"All {len(TASKS)} task checks validated (initial fail where required, reference solution passes).")


def write_onesh_config(cfg_dir: Path):
    (cfg_dir / "onesh").mkdir(parents=True, exist_ok=True)
    (cfg_dir / "onesh" / "config.toml").write_text(
        f'''model = "{MODEL}"

[agent]
depth = 1
concurrency = 10

[goal]
judge = "inherit"
max_resumes = 3
stagnation_limit = 3

[compact]
strategy = "auto"
threshold = 0.85
reserve_tokens = 16384
keep_recent_tokens = 32768

[models]
catalog = "models.dev"
refresh_hours = 24

[models.overrides."{MODEL}"]
context_limit = 1000000
max_output = 384000
input_cost = 0.15
output_cost = 0.60
cache_read_cost = 0.003

[providers.opencode-go]
send_reasoning_content = true
thinking = true
reasoning_effort = "high"
max_tokens = 384000
'''
    )


def onesh_run(onesh_bin: Path, workdir: Path, task: dict, run_dir: Path, timeout: int = 180):
    out_dir = run_dir / "onesh"
    cfg = out_dir / "config"
    state = out_dir / "state"
    cache = out_dir / "cache"
    data = out_dir / "data"
    home = out_dir / "home"
    for d in [cfg, state, cache, data, home]:
        d.mkdir(parents=True, exist_ok=True)
    write_onesh_config(cfg)
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(home),
        "TERM": "dumb",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "XDG_CONFIG_HOME": str(cfg),
        "XDG_DATA_HOME": str(data),
        "XDG_STATE_HOME": str(state),
        "XDG_CACHE_HOME": str(cache),
        "OPENCODE_API_KEY": os.environ["OPENCODE_API_KEY"],
    }
    if task["goal"] is not None:
        (workdir / "GOAL.md").write_text(task["goal"] + "\n")
        args = [
            str(onesh_bin),
            "-C",
            str(workdir),
            "--goal",
            "GOAL.md",
            "--check",
            task["check"],
            "--judge",
            "inherit",
            "--json",
        ]
    else:
        args = [
            str(onesh_bin),
            "-C",
            str(workdir),
            "-p",
            task["prompt"],
            "--json",
        ]
    started = time.monotonic()
    timed_out = False
    try:
        p = subprocess.run(
            args,
            cwd=workdir,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
        exit_code = p.returncode
        stdout, stderr = p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        timed_out = True
        exit_code = 124
        stdout = (e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or ""))
        stderr = (e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or ""))
    elapsed = time.monotonic() - started
    parsed = None
    try:
        parsed = json.loads(stdout.strip())
    except Exception:
        parsed = None
    session_events = []
    sessions_root = state / "onesh" / "sessions"
    if sessions_root.is_dir():
        files = list(sessions_root.rglob("*.jsonl"))
        if files:
            files.sort(key=lambda p: p.stat().st_mtime)
            try:
                session_events = [
                    json.loads(line)
                    for line in files[-1].read_text().splitlines()
                    if line.strip()
                ]
            except Exception:
                session_events = []
    metrics = normalize_onesh(parsed, session_events, exit_code, timed_out, elapsed)
    metrics["stdout"] = stdout
    metrics["stderr"] = stderr
    metrics["args"] = args
    return metrics


def normalize_onesh(parsed, events, exit_code, timed_out, elapsed):
    res = {
        "exit_code": exit_code,
        "timed_out": timed_out,
        "elapsed_sec": round(elapsed, 3),
        "requests": 0,
        "prompt_tokens_total": None,
        "miss_input_tokens": None,
        "cache_hit_tokens": None,
        "output_tokens": None,
        "cost_usd": None,
        "cache_reported": False,
        "usage_reported": False,
        "tool_calls": 0,
        "used_agent_cli": False,
        "used_instructions_cli": False,
        "goal_status": None,
        "judge_error": None,
        "final_answer": None,
    }
    if parsed:
        res["final_answer"] = parsed.get("final_answer")
        res["goal_status"] = parsed.get("goal_status")
        res["judge_error"] = parsed.get("judge_error")
        st = parsed.get("stats") or {}
        res["requests"] = st.get("requests", 0) or 0
        if st.get("input_tokens") is not None:
            res["usage_reported"] = True
            res["prompt_tokens_total"] = st.get("input_tokens")
            res["miss_input_tokens"] = st.get("cache_miss_tokens")
            res["cache_hit_tokens"] = st.get("cache_hit_tokens")
            res["output_tokens"] = st.get("output_tokens")
            res["cache_reported"] = (
                st.get("cache_hit_tokens") is not None
                and st.get("cache_miss_tokens") is not None
            )
    # Sum usage across session events (assistant main turns + judge calls) to
    # account for judge API usage in Goal tasks.
    tot_in = tot_out = 0
    hit = miss = 0
    have_usage = False
    have_cache = False
    requests = 0
    for ev in events:
        kind = ev.get("kind")
        usage = None
        if kind == "assistant":
            usage = ev.get("usage")
            requests += 1
            for tc in (ev.get("tool_calls") or []):
                if isinstance(tc, dict):
                    res["tool_calls"] += 1
                    args = (tc.get("function") or {}).get("arguments") or ""
                    if "instructions" in args:
                        res["used_instructions_cli"] = True
                    if "agent " in args or '"agent"' in args or " agent" in args:
                        res["used_agent_cli"] = True
        elif kind == "judge":
            usage = ev.get("usage")
            requests += 1
        if isinstance(usage, dict) and usage.get("input_tokens") is not None:
            have_usage = True
            inp = int(usage.get("input_tokens") or 0)
            out = int(usage.get("output_tokens") or 0)
            tot_in += inp
            tot_out += out
            h = usage.get("cache_hit_tokens")
            m = usage.get("cache_miss_tokens")
            if h is not None and m is not None:
                have_cache = True
                hit += int(h)
                miss += int(m)
    if have_usage:
        res["usage_reported"] = True
        res["requests"] = requests
        res["prompt_tokens_total"] = tot_in
        res["output_tokens"] = tot_out
        if have_cache:
            res["cache_reported"] = True
            res["cache_hit_tokens"] = hit
            res["miss_input_tokens"] = miss
            res["cache_hit_rate"] = hit / (hit + miss) if (hit + miss) else None
            res["cost_usd"] = round(
                (miss * INPUT_COST + hit * CACHE_READ_COST + tot_out * OUTPUT_COST) / 1e6, 8
            )
        else:
            res["cost_usd"] = round((tot_in * INPUT_COST + tot_out * OUTPUT_COST) / 1e6, 8)
    return res


def omp_run(omp_bin: Path, workdir: Path, task: dict, run_dir: Path, timeout: int = 180):
    out_dir = run_dir / "omp"
    home = out_dir / "home"
    agent_dir = out_dir / "agent"
    for d in [home, agent_dir]:
        d.mkdir(parents=True, exist_ok=True)
    if task["goal"] is not None:
        prompt = (
            task["goal"]
            + "\n\nWork in the current directory. Complete the task fully, verify the result, and report what you verified."
        )
    else:
        prompt = task["prompt"]
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(home),
        "TERM": "dumb",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PI_CODING_AGENT_DIR": str(agent_dir),
        "OPENCODE_API_KEY": os.environ["OPENCODE_API_KEY"],
    }
    args = [
        str(omp_bin),
        "-p",
        "--model",
        MODEL,
        "--auto-approve",
        "--mode",
        "json",
        "--max-cost",
        "0.50",
        prompt,
    ]
    started = time.monotonic()
    timed_out = False
    try:
        p = subprocess.run(
            args,
            cwd=workdir,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
        exit_code = p.returncode
        stdout, stderr = p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        timed_out = True
        exit_code = 124
        stdout = (e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or ""))
        stderr = (e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or ""))
    elapsed = time.monotonic() - started
    metrics = normalize_omp(stdout, exit_code, timed_out, elapsed)
    metrics["stdout"] = stdout[-20000:]
    metrics["stderr"] = stderr[-10000:]
    metrics["args"] = args
    return metrics


def normalize_omp(stdout, exit_code, timed_out, elapsed):
    res = {
        "exit_code": exit_code,
        "timed_out": timed_out,
        "elapsed_sec": round(elapsed, 3),
        "requests": 0,
        "prompt_tokens_total": None,
        "miss_input_tokens": None,
        "cache_hit_tokens": None,
        "output_tokens": None,
        "cost_usd": None,
        "cache_reported": False,
        "usage_reported": False,
        "tool_calls": 0,
        "used_agent_cli": None,
        "used_instructions_cli": None,
        "goal_status": None,
        "judge_error": None,
        "final_answer": None,
    }
    seen = set()
    tot_input = tot_cacheread = tot_output = 0
    tot_cost = 0.0
    have_usage = False
    have_cache = False
    tool_calls = 0
    last_text = None
    for line in stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except Exception:
            continue
        etype = ev.get("type")
        if etype in ("tool_execution_start", "tool_call"):
            tool_calls += 1
        msg = ev.get("message") if isinstance(ev.get("message"), dict) else None
        if etype == "message_end" and msg and msg.get("role") == "assistant":
            rid = msg.get("responseId") or msg.get("timestamp")
            if rid in seen:
                continue
            seen.add(rid)
            usage = msg.get("usage")
            if isinstance(usage, dict) and (usage.get("totalTokens") or 0) > 0:
                have_usage = True
                inp = int(usage.get("input") or 0)
                cr = int(usage.get("cacheRead") or 0)
                out = int(usage.get("output") or 0)
                tot_input += inp
                tot_cacheread += cr
                tot_output += out
                have_cache = True
                cost = usage.get("cost") or {}
                tot_cost += float(cost.get("total") or 0.0)
            for item in (msg.get("content") or []):
                if isinstance(item, dict) and item.get("type") == "text":
                    last_text = item.get("text")
        elif etype == "agent_end" and isinstance(ev.get("messages"), list):
            for m in ev["messages"]:
                if isinstance(m, dict) and m.get("role") == "assistant":
                    for item in (m.get("content") or []):
                        if isinstance(item, dict) and item.get("type") == "text":
                            last_text = item.get("text")
    if have_usage:
        res["usage_reported"] = True
        res["requests"] = len(seen)
        res["prompt_tokens_total"] = tot_input + tot_cacheread
        res["miss_input_tokens"] = tot_input
        res["cache_hit_tokens"] = tot_cacheread
        res["output_tokens"] = tot_output
        res["cache_reported"] = have_cache
        res["cache_hit_rate"] = (
            tot_cacheread / (tot_input + tot_cacheread)
            if (tot_input + tot_cacheread) > 0
            else None
        )
        res["cost_usd"] = round(tot_cost, 8)
    res["tool_calls"] = tool_calls
    res["final_answer"] = last_text
    return res


def summarize(results):
    systems = sorted({r["system"] for r in results})
    summary = {"systems": {}, "categories": {}, "runs": len(results)}
    for sysname in systems:
        rs = [r for r in results if r["system"] == sysname]
        succ = [r for r in rs if r["success"]]
        rep = [r for r in rs if r.get("usage_reported")]
        def total(key):
            vals = [r.get(key) for r in rep if r.get(key) is not None]
            return sum(vals) if vals else None
        prompt = total("prompt_tokens_total")
        miss = total("miss_input_tokens")
        hit = total("cache_hit_tokens")
        out = total("output_tokens")
        cost = sum((r.get("cost_usd") or 0.0) for r in rep) if rep else None
        elapsed = sorted(r["elapsed_sec"] for r in rs)
        summary["systems"][sysname] = {
            "runs": len(rs),
            "successes": len(succ),
            "success_rate": round(len(succ) / len(rs), 4) if rs else None,
            "usage_reported_runs": len(rep),
            "cache_reported_runs": sum(1 for r in rs if r.get("cache_reported")),
            "prompt_tokens_total": prompt,
            "miss_input_tokens": miss,
            "cache_hit_tokens": hit,
            "output_tokens": out,
            "cache_hit_rate": (round(hit / (hit + miss), 4) if hit is not None and miss is not None and (hit + miss) > 0 else None),
            "cost_usd_total": round(cost, 6) if cost is not None else None,
            "miss_input_per_success": (round(miss / len(succ), 1) if miss is not None and succ else None),
            "cost_per_success_usd": (round(cost / len(succ), 6) if cost is not None and succ else None),
            "elapsed_median_sec": round(statistics.median(elapsed), 3) if elapsed else None,
            "elapsed_p90_sec": (round(sorted(elapsed)[int(len(elapsed) * 0.9) - 1], 3) if elapsed else None),
            "timeouts": sum(1 for r in rs if r.get("timed_out")),
            "check_failures": sum(1 for r in rs if not r.get("check_passed")),
            "process_failures": sum(1 for r in rs if r.get("exit_code") != 0),
        }
    cats = sorted({r["category"] for r in results})
    for cat in cats:
        summary["categories"][cat] = {}
        for sysname in systems:
            rs = [r for r in results if r["system"] == sysname and r["category"] == cat]
            if not rs:
                continue
            succ = [r for r in rs if r["success"]]
            rep = [r for r in rs if r.get("usage_reported")]
            miss = sum((r.get("miss_input_tokens") or 0) for r in rep) if rep else None
            hit = sum((r.get("cache_hit_tokens") or 0) for r in rep) if rep else None
            cost = sum((r.get("cost_usd") or 0.0) for r in rep) if rep else None
            summary["categories"][cat][sysname] = {
                "runs": len(rs),
                "successes": len(succ),
                "success_rate": round(len(succ) / len(rs), 4),
                "miss_input_tokens": miss,
                "cache_hit_tokens": hit,
                "cache_hit_rate": (round(hit / (hit + miss), 4) if miss is not None and hit is not None and (hit + miss) > 0 else None),
                "cost_usd_total": round(cost, 6) if cost is not None else None,
                "elapsed_median_sec": round(statistics.median([r["elapsed_sec"] for r in rs]), 3),
            }
    return summary


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--systems", default="onesh,omp")
    ap.add_argument("--only", default="", help="comma-separated task ids or substrings")
    ap.add_argument("--out", default=str(REPO / "eval" / "results" / "comparison.json"))
    ap.add_argument("--logs", default=str(REPO / "eval" / "results" / "logs"))
    ap.add_argument("--onesh-bin", default=str(REPO / "target" / "release" / "onesh"))
    ap.add_argument("--omp-bin", default=shutil.which("omp") or "omp")
    ap.add_argument("--force", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return
    if not os.environ.get("OPENCODE_API_KEY"):
        raise SystemExit("OPENCODE_API_KEY is not set in the environment")
    systems = [s.strip() for s in args.systems.split(",") if s.strip()]
    onesh_bin = Path(args.onesh_bin)
    omp_bin = Path(args.omp_bin)
    if "onesh" in systems and not onesh_bin.is_file():
        raise SystemExit(f"onesh binary not found: {onesh_bin} (run cargo build --release)")
    if "omp" in systems and not omp_bin.is_file():
        raise SystemExit(f"omp binary not found: {omp_bin}")
    only = [s.strip() for s in args.only.split(",") if s.strip()]
    tasks = [t for t in TASKS if not only or any(o in t["id"] or o == t["category"] for o in only)]
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    logs_dir = Path(args.logs)
    logs_dir.mkdir(parents=True, exist_ok=True)
    existing = []
    if out_path.is_file() and not args.force:
        try:
            existing = json.loads(out_path.read_text()).get("results", [])
        except Exception:
            existing = []
    completed = {(r["task"], r["system"], r["trial"]) for r in existing}
    results = list(existing)
    total_planned = len(tasks) * args.runs * len(systems)
    done_count = 0
    for ti, task in enumerate(tasks):
        for trial in range(args.runs):
            order = systems if (ti + trial) % 2 == 0 else list(reversed(systems))
            for sysname in order:
                key = (task["id"], sysname, trial)
                if key in completed and not args.force:
                    done_count += 1
                    continue
                run_root = Path(tempfile.mkdtemp(prefix=f"onesh-eval-{task['id']}-{sysname}-{trial}-"))
                try:
                    workdir = run_root / "ws"
                    home = run_root / "home"
                    workdir.mkdir()
                    home.mkdir()
                    ensure_paths(workdir, task["files"])
                    run_dir = run_root / "run"
                    run_dir.mkdir()
                    if sysname == "onesh":
                        m = onesh_run(onesh_bin, workdir, task, run_dir)
                    else:
                        m = omp_run(omp_bin, workdir, task, run_dir)
                    check_code, check_out, check_err = run_check(task, workdir, home)
                    log_path = logs_dir / f"{task['id']}.{sysname}.t{trial}.json"
                    log_path.write_text(
                        json.dumps(
                            {
                                "task": task["id"],
                                "system": sysname,
                                "trial": trial,
                                "metrics": {k: v for k, v in m.items() if k not in ("stdout", "stderr")},
                                "stdout": m.get("stdout"),
                                "stderr": m.get("stderr"),
                                "check_exit": check_code,
                                "check_stdout": check_out,
                                "check_stderr": check_err,
                            },
                            indent=2,
                        )
                    )
                    rec = {
                        "task": task["id"],
                        "category": task["category"],
                        "trial": trial,
                        "system": sysname,
                        "order_index": order.index(sysname),
                        "check_passed": check_code == 0,
                        "check_exit": check_code,
                        "success": check_code == 0 and m["exit_code"] == 0 and not m["timed_out"],
                        "log_path": str(log_path),
                    }
                    rec.update({k: v for k, v in m.items() if k not in ("stdout", "stderr", "args")})
                    results.append(rec)
                    existing.append(rec)
                    completed.add(key)
                    out_path.write_text(
                        json.dumps(
                            {
                                "model": MODEL,
                                "endpoint": OPENCODE_GO_URL,
                                "runs_per_task": args.runs,
                                "summary": summarize(results),
                                "results": results,
                            },
                            indent=2,
                        )
                    )
                    done_count += 1
                    status = "PASS" if rec["success"] else "FAIL"
                    print(
                        f"[{done_count}/{total_planned}] {task['id']} trial={trial} {sysname} {status} check={check_code} exit={m['exit_code']} {m['elapsed_sec']}s req={m['requests']} miss={m['miss_input_tokens']} hit={m['cache_hit_tokens']}",
                        flush=True,
                    )
                finally:
                    shutil.rmtree(run_root, ignore_errors=True)
    final = {
        "model": MODEL,
        "endpoint": OPENCODE_GO_URL,
        "runs_per_task": args.runs,
        "summary": summarize(results),
        "results": results,
    }
    out_path.write_text(json.dumps(final, indent=2))
    print(json.dumps(final["summary"], indent=2))


if __name__ == "__main__":
    main()
