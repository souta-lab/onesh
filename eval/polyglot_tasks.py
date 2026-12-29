#!/usr/bin/env python3
"""Open-source benchmark adapter: Aider Polyglot Benchmark (Python subset).

Source: https://github.com/Aider-AI/polyglot-benchmark
Pinned commit used for measured runs: 7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f
The repository is cloned outside the project (default /tmp/harness-tools/polyglot-benchmark);
set POLYGLOT_BENCH_ROOT to override. Each task copies only non-hidden exercise
files (no .meta reference solution), uses the exercise's original unittest
suite for checking, and restores tests before checking to prevent edits to tests.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

DEFAULT_ROOT = "/tmp/harness-tools/polyglot-benchmark"
PINNED_COMMIT = "7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f"

# Fixed 8-task stratified subset (easy/medium/hard) selected before running
# any agent; all are pure-Python and need only the standard library + unittest.
TASK_IDS = [
    "grade-school",
    "wordy",
    "bowling",
    "tree-building",
    "poker",
    "forth",
    "zipper",
    "sgf-parsing",
]

# Predeclared extension set for the harder multi-file/logic/I/O exercises.
HARD_TASK_IDS = [
    "zebra-puzzle",
    "go-counting",
    "paasio",
    "rest-api",
]


def all_task_ids():
    return TASK_IDS + HARD_TASK_IDS


def root_dir(root=None):
    return Path(root or os.environ.get("POLYGLOT_BENCH_ROOT", DEFAULT_ROOT))


def load_tasks(root=None, task_ids=None):
    base = root_dir(root) / "python" / "exercises" / "practice"
    tasks = []
    for slug in (task_ids or TASK_IDS):
        d = base / slug
        if not d.is_dir():
            raise FileNotFoundError(f"polyglot exercise missing: {d}")
        cfg = json.loads((d / ".meta" / "config.json").read_text())
        files = cfg.get("files", {})
        solution_files = files.get("solution", [])
        if len(solution_files) != 1:
            raise ValueError(f"unexpected solution files for {slug}: {solution_files}")
        docs = []
        for name in ("instructions.md", "instructions.append.md"):
            p = d / ".docs" / name
            if p.is_file():
                docs.append(p.read_text().strip())
        instructions = "\n\n".join(x for x in docs if x)
        sol = solution_files[0]
        prompt = (
            f"Solve this Exercism Python exercise in the current directory.\n"
            f"Implement the solution in `{sol}`. Do not modify tests.\n"
            f"Run the tests with: python3 -m unittest discover -s . -p '*_test.py'\n\n"
            f"{instructions}\n"
        )
        tasks.append({
            "id": f"poly_{slug.replace('-', '_')}",
            "slug": slug,
            "category": "polyglot_python",
            "language": "python",
            "prompt": prompt,
            "solution_files": solution_files,
            "source_dir": str(d),
        })
    return tasks


def task_by_id(task_id, root=None):
    for t in load_tasks(root, all_task_ids()):
        if t["id"] == task_id or t["slug"] == task_id:
            return t
    raise KeyError(task_id)


def copy_visible(src: Path, dst: Path):
    """Copy exercise files except hidden metadata (.meta, .docs, .approaches) and tests."""
    dst.mkdir(parents=True, exist_ok=True)
    for x in src.iterdir():
        if x.name.startswith("."):
            continue
        if x.is_dir():
            shutil.copytree(x, dst / x.name, dirs_exist_ok=True)
        else:
            shutil.copy2(x, dst / x.name)


def setup_workspace(task, ws: Path):
    copy_visible(Path(task["source_dir"]), ws)


def test_files(task):
    src = Path(task["source_dir"])
    out = []
    for x in src.iterdir():
        if x.is_file() and (x.name.endswith("_test.py") or x.name.startswith("test_") or x.name == "test_utils.py"):
            out.append(x.name)
    return out


def restore_tests(task, ws: Path):
    src = Path(task["source_dir"])
    for name in test_files(task):
        shutil.copy2(src / name, ws / name)


def check(task, ws: Path, timeout=120):
    restore_tests(task, ws)
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1"}
    try:
        p = subprocess.run(
            ["python3", "-m", "unittest", "discover", "-s", ".", "-p", "*_test.py"],
            cwd=ws, env=env, capture_output=True, text=True, timeout=timeout,
        )
        return p.returncode, p.stdout[-4000:], p.stderr[-4000:]
    except subprocess.TimeoutExpired as e:
        return 124, "", f"check timeout after {timeout}s"


def reference_solution(task, ws: Path):
    shutil.copy2(Path(task["source_dir"]) / ".meta" / "example.py", ws / task["solution_files"][0])


def self_test(root=None, task_ids=None):
    tasks = load_tasks(root, task_ids or all_task_ids())
    for task in tasks:
        with tempfile.TemporaryDirectory(prefix="poly-selftest-") as td:
            ws = Path(td) / task["slug"]
            setup_workspace(task, ws)
            init_rc, _, _ = check(task, ws, timeout=60)
            if init_rc == 0:
                raise AssertionError(f"{task['id']} initial stub unexpectedly passes")
            reference_solution(task, ws)
            ref_rc, out, err = check(task, ws, timeout=60)
            if ref_rc != 0:
                raise AssertionError(f"{task['id']} reference fails: {err[-500:] or out[-500:]}")
        print(f"ok {task['id']}")
    print(f"All {len(tasks)} polyglot checks validated.")


if __name__ == "__main__":
    self_test(sys.argv[1] if len(sys.argv) > 1 else None)
