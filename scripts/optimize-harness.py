#!/usr/bin/env python3
"""Harness optimization: let a model improve claw's harness, keep what helps.

Step 4 of the plan in TODO.md (after the task suite in evals/, the harness
hooks in docs/harness-hooks.md and the sandbox in scripts/run-evals.py).

  1. Run the task suite with the starting harness (none, or --start DIR):
     the baseline, and the current best.
  2. Each round, an "engineer" (claw itself, with --engineer-model, in a
     sandboxed workspace) gets the hook protocol, the best harness so far,
     the failed runs (what the model did, what the check said) and the
     earlier rounds, and writes a candidate harness.
  3. The candidate is checked: only the four hook names and small helpers,
     nothing naming a task or the hidden checks (no overfitting by lookup),
     and every hook answers a sample input with valid JSON in time.
  4. The suite runs with the candidate (sandboxed). It replaces the best
     only if it passes more runs, or as many in clearly less time, and
     passes no fewer of the --holdout tasks, whose failures the engineer
     never sees.

Everything lands in evals/optimize/<time>/ (git-ignored): each round's
engineer workspace, frozen candidate, results and verdict, best/ (the
winning harness) and report.json.

  scripts/optimize-harness.py --model local/qwen4-35b-a3b-uncensored --rounds 3 \\
      --repeat 2 --holdout csv-answer

Cost: rounds x (one engineer turn + tasks x repeat claw runs); about
30 minutes per suite run on the local model.
"""

import argparse
import datetime as dt
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parent.parent
STAGES = ("init_context", "hint", "check_action", "recover")
MAX_CANDIDATE_BYTES = 200_000
HOOK_SMOKE_TIMEOUT = 15
ENGINEER_MARK = "HARNESS-ENGINEER"


def load_evals():
    spec = importlib.util.spec_from_file_location("run_evals", ROOT / "scripts" / "run-evals.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


EVALS = load_evals()


def score(results, holdout):
    passes = sum(result["passed"] for result in results)
    held = sum(result["passed"] for result in results if result["task"] in holdout)
    seconds = sum(result["seconds"] for result in results)
    return {"passes": passes, "runs": len(results), "holdout_passes": held, "seconds": round(seconds, 1)}


def better(candidate, best):
    """Whether `candidate` should replace `best`: more passes, or as many
    in under 90% of the time; never fewer holdout passes."""
    if candidate["holdout_passes"] < best["holdout_passes"]:
        return False
    if candidate["passes"] > best["passes"]:
        return True
    return candidate["passes"] == best["passes"] and candidate["seconds"] < 0.9 * best["seconds"]


def mask_hidden(text):
    """Check output with the hidden check's location masked: the engineer
    should fix habits, not learn where the grader lives."""
    return text.replace(EVALS.CHECK_DIR, "<check>")


def failures_report(tasks, results, holdout):
    by_name = {task["name"]: task for task in tasks}
    lines = ["# Failed runs", ""]
    failed = [result for result in results if not result["passed"] and result["task"] not in holdout]
    if not failed:
        lines.append("None of the runs you can see failed; look for runs that were slow or used many tool calls.")
    for result in failed:
        task = by_name[result["task"]]
        lines += [
            f"## {result['task']} (run {result['attempt']})",
            "",
            f"Prompt: {task['prompt']}",
            "",
            f"Seconds: {result['seconds']}, model replies: {result.get('iterations')}, tool calls: {result.get('tool_calls')}",
            "",
            "What the model did:",
            "```",
            *(result.get("trace") or ["(no tool calls)"]),
            "```",
            "",
            "Its final answer:",
            "```",
            result.get("final_message") or "(none)",
            "```",
            "",
            "What the check reported:",
            "```",
            mask_hidden((result.get("check_output") or "")[-1500:]),
            "```",
        ]
        if result.get("claw_error"):
            lines += ["", "claw's error:", "```", result["claw_error"], "```"]
        lines.append("")
    passed = sorted({result["task"] for result in results if result["passed"] and result["task"] not in holdout})
    lines += ["# Runs that passed (keep them passing)", "", ", ".join(passed) or "(none)", ""]
    return "\n".join(lines)


def history_report(rounds):
    if not rounds:
        return "# Earlier rounds\n\nThis is the first round.\n"
    lines = ["# Earlier rounds", ""]
    for entry in rounds:
        line = f"- round {entry['round']}: {entry['verdict']}"
        if entry.get("score"):
            line += f" ({entry['score']['passes']}/{entry['score']['runs']} passed)"
        if entry.get("reason"):
            line += f": {entry['reason']}"
        lines.append(line)
    return "\n".join(lines) + "\n"


ENGINEER_PROMPT = f"""{ENGINEER_MARK}
You improve the harness of a coding agent (claw), not the agent's model.
Read HARNESS.md (the hook protocol), FAILURES.md (runs of a task suite that
failed with the current harness: what the model did and what the check
said), HISTORY.md (earlier attempts) and the current harness in
./candidate/ (may be empty).

Edit ./candidate/ so that more tasks of this kind succeed: hooks named
init_context, hint, check_action and/or recover (executables: a #! line,
Python 3 stdlib or POSIX sh), plus small helper files if you need them.
Aim at the general mistakes behind the failures (skipping the tests,
editing before reading, giving up after an error, a wrong final format),
not at these particular tasks: the harness is scored on tasks you can't
see, and a harness naming a task, its files or its answers is rejected.
Keep hooks fast (a few seconds) and quiet: print one JSON object or
nothing. Only change files inside ./candidate/. Hooks get the fields
HARNESS.md lists (a call is {{"name", "input"}}). Once each hook you changed
has answered one sample input correctly (pipe JSON into it), stop and
finish with a short note of what you changed and why: the suite run, not
you, decides whether it helps.
"""


def prepare_engineer(workspace, best_dir, tasks, results, holdout, rounds):
    workspace.mkdir(parents=True)
    shutil.copy(ROOT / "docs" / "harness-hooks.md", workspace / "HARNESS.md")
    candidate = workspace / "candidate"
    if best_dir:
        shutil.copytree(best_dir, candidate)
    else:
        candidate.mkdir()
    (workspace / "FAILURES.md").write_text(failures_report(tasks, results, holdout), encoding="utf-8")
    (workspace / "HISTORY.md").write_text(history_report(rounds), encoding="utf-8")
    return candidate


def run_engineer(opts, workspace):
    command = [
        opts.claw, "--permission-mode", "workspace-write",
        *(["--model", opts.engineer_model] if opts.engineer_model else []),
        "--output-format", "json", "prompt", ENGINEER_PROMPT,
    ]
    if opts.sandbox:
        readable = [Path(opts.claw)] if opts.claw.startswith("/tmp/") else []
        command = EVALS.sandbox_command(command, workspace, readable=readable, writable=[])
    env = dict(os.environ)
    env.pop("CLAW_HARNESS_DIR", None)
    try:
        done = subprocess.run(
            command, cwd=workspace, env=env, capture_output=True, text=True,
            timeout=opts.engineer_timeout, stdin=subprocess.DEVNULL,
        )
    except subprocess.TimeoutExpired:
        # Its files may well be done (a model that keeps polishing): judge
        # the candidate as it stands.
        (workspace / "ENGINEER-REPLY.md").write_text(
            f"(timed out after {opts.engineer_timeout}s)\n", encoding="utf-8"
        )
        return True, f"the engineer timed out after {opts.engineer_timeout}s; its candidate is judged as it stands"
    report = EVALS.last_json_object(done.stdout) or {}
    (workspace / "ENGINEER-REPLY.md").write_text(str(report.get("message") or done.stdout[-4000:]), encoding="utf-8")
    if done.returncode != 0:
        return False, f"the engineer's claw run failed: {(done.stderr or done.stdout).strip()[-500:]}"
    return True, ""


# Sample inputs per hook, as claw sends them (docs/harness-hooks.md). Several
# per stage: a hook that only works on the one input it was tried on (a hint
# hook that fails on the first request of a turn, with no calls yet) used to
# pass and then fail on every real turn.
SMOKE_INPUTS = {
    "init_context": [
        {"prompt": "Fix the failing test in this project."},
        {"prompt": ""},
    ],
    "hint": [
        {"thread": "t", "request": 1, "last_calls": [], "last_results": []},
        {
            "thread": "t", "request": 2,
            "last_calls": [{"name": "bash", "input": {"command": "python3 -m unittest"}}],
            "last_results": [{"output": "FAILED (failures=1)", "is_error": False}],
        },
        {
            "thread": "child-1", "request": 7,
            "last_calls": [
                {"name": "read_file", "input": {"path": "src/app.py"}},
                {"name": "edit_file", "input": {"path": "src/app.py", "old_string": "a", "new_string": "b"}},
            ],
            "last_results": [
                {"output": "1\tdef main():", "is_error": False},
                {"output": "old_string not found", "is_error": True},
            ],
        },
    ],
    "check_action": [
        {"thread": "t", "tool": "bash", "input": {"command": "ls"}},
        {"thread": "t", "tool": "write_file", "input": {"path": "notes.txt", "content": "x"}},
    ],
    "recover": [
        {"thread": "t", "tool": "bash", "input": {"command": "python3 -m unittest"},
         "output": "AssertionError: 2 != 3", "is_error": True},
        {"thread": "t", "tool": "read_file", "input": {"path": "README.md"},
         "output": "", "is_error": False},
    ],
}

# The text field each answer may carry (`check_action` is checked apart).
ANSWER_TEXT = {"init_context": "context", "hint": "hint", "recover": "note"}


def answer_problem(stage, answer):
    """Why `answer` breaks the hook contract, or None."""
    if not isinstance(answer, dict):
        return "printed JSON that is not an object"
    if stage in ANSWER_TEXT:
        field = ANSWER_TEXT[stage]
        if field in answer and not isinstance(answer[field], str):
            return f"answered {field!r} with {type(answer[field]).__name__}, not text"
        return None
    decision = answer.get("decision")
    if decision not in (None, "allow", "deny", "rewrite"):
        return f"answered an unknown decision {decision!r}"
    if decision == "deny" and not isinstance(answer.get("reason", ""), str):
        return "answered a deny whose reason is not text"
    if decision == "rewrite" and not isinstance(answer.get("input"), dict):
        return "answered a rewrite without an input object"
    return None


def validate(candidate, tasks, sandbox):
    """Why `candidate` can't be used, or None."""
    hooks = [stage for stage in STAGES if (candidate / stage).is_file()]
    if not hooks:
        return "no hook (init_context, hint, check_action or recover) in candidate/"
    files = [path for path in candidate.rglob("*") if path.is_file()]
    if sum(path.stat().st_size for path in files) > MAX_CANDIDATE_BYTES:
        return f"candidate is larger than {MAX_CANDIDATE_BYTES} bytes"
    forbidden = [task["name"] for task in tasks] + [".eval_check", "evals/tasks", "solution/"]
    for path in files:
        text = path.read_text(encoding="utf-8", errors="replace")
        for word in forbidden:
            if word in text:
                return f"{path.relative_to(candidate)} names `{word}` (task-specific knowledge)"
    with tempfile.TemporaryDirectory(prefix="harness-smoke-") as scratch:
        for stage in hooks:
            program = candidate / stage
            program.chmod(program.stat().st_mode | 0o111)
            command = [str(program)]
            if sandbox:
                command = EVALS.sandbox_command(command, Path(scratch), readable=[candidate] if str(candidate).startswith("/tmp/") else [], writable=[])
            for sample in SMOKE_INPUTS[stage]:
                stdin = json.dumps({"stage": stage, "cwd": scratch, **sample})
                try:
                    done = subprocess.run(command, input=stdin, capture_output=True, text=True,
                                          timeout=HOOK_SMOKE_TIMEOUT, cwd=scratch)
                except subprocess.TimeoutExpired:
                    return f"{stage} took longer than {HOOK_SMOKE_TIMEOUT}s on a sample input"
                except OSError as error:
                    return f"{stage} could not run: {error}"
                if done.returncode != 0:
                    return f"{stage} exited {done.returncode} on {stdin[:200]}: {done.stderr.strip()[-300:]}"
                out = done.stdout.strip()
                if not out:
                    continue
                try:
                    answer = json.loads(out)
                except ValueError:
                    return f"{stage} printed something other than JSON: {out[:200]}"
                problem = answer_problem(stage, answer)
                if problem:
                    return f"{stage} {problem}"
    return None


def evaluate(opts, tasks, harness, out_file):
    run_args = SimpleNamespace(
        claw=opts.claw, model=opts.model, repeat=opts.repeat, timeout=opts.timeout,
        keep=False, harness=str(harness) if harness else None, sandbox=opts.sandbox,
        out=str(out_file.parent),
    )
    results = EVALS.run_suite(run_args, tasks)
    EVALS.write_results(run_args, results, EVALS.summarize(results), path=out_file)
    return results


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--claw", default=os.environ.get("CLAW_BIN", "claw"))
    parser.add_argument("--model", help="the model the tasks run on")
    parser.add_argument("--engineer-model", help="the model that writes candidates (default: --model)")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--repeat", type=int, default=2, help="runs per task and harness")
    parser.add_argument("--only", action="append", help="tasks whose name contains this")
    parser.add_argument("--holdout", action="append", default=[], help="task never shown to the engineer (repeatable)")
    parser.add_argument("--start", help="harness to start from (default: none)")
    parser.add_argument("--baseline", help="results file of an earlier run with the --start harness, used instead of running the baseline again")
    parser.add_argument("--tasks", default=str(EVALS.TASKS))
    parser.add_argument("--out", help="output directory (default: evals/optimize/<time>)")
    parser.add_argument("--timeout", type=int, default=900, help="seconds per task run")
    parser.add_argument("--engineer-timeout", type=int, default=1800)
    parser.add_argument("--sandbox", choices=["on", "off"], default="on",
                        help="bubblewrap for every claw run and hook (default on: candidates are untrusted code)")
    opts = parser.parse_args(argv)

    if os.sep in opts.claw:
        opts.claw = str(Path(opts.claw).resolve())
    elif shutil.which(opts.claw):
        opts.claw = shutil.which(opts.claw)
    if not Path(opts.claw).is_file():
        print(f"claw binary not found: {opts.claw}", file=sys.stderr)
        return 2
    opts.sandbox = opts.sandbox == "on"
    if opts.sandbox and shutil.which("bwrap") is None:
        print("the sandbox needs bubblewrap (bwrap); install it or pass --sandbox off", file=sys.stderr)
        return 2
    opts.engineer_model = opts.engineer_model or opts.model
    tasks = EVALS.load_tasks(opts.tasks, opts.only)
    if not tasks:
        print("no tasks found", file=sys.stderr)
        return 2
    holdout = set(opts.holdout)
    unknown = holdout - {task["name"] for task in tasks}
    if unknown:
        print(f"unknown --holdout task(s): {', '.join(sorted(unknown))}", file=sys.stderr)
        return 2
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    # Absolute: the sandbox binds these paths, and claw runs elsewhere.
    out = (Path(opts.out) if opts.out else ROOT / "evals" / "optimize" / stamp).resolve()
    out.mkdir(parents=True, exist_ok=True)

    best_dir = None
    if opts.start:
        best_dir = out / "start"
        shutil.copytree(opts.start, best_dir)
    if opts.baseline:
        best_results = [
            result for result in json.loads(Path(opts.baseline).read_text(encoding="utf-8"))["results"]
            if result["task"] in {task["name"] for task in tasks}
        ]
        missing = {task["name"] for task in tasks} - {result["task"] for result in best_results}
        if missing:
            print(f"--baseline has no runs of: {', '.join(sorted(missing))}", file=sys.stderr)
            return 2
        shutil.copy(opts.baseline, out / "baseline.json")
        print(f"== baseline from {opts.baseline}", flush=True)
    else:
        print(f"== baseline ({best_dir or 'no harness'})", flush=True)
        best_results = evaluate(opts, tasks, best_dir, out / "baseline.json")
    best_score = score(best_results, holdout)
    baseline_score = dict(best_score)
    print(f"baseline: {best_score['passes']}/{best_score['runs']} passed", flush=True)
    rounds = []
    for number in range(1, opts.rounds + 1):
        started = time.monotonic()
        round_dir = out / f"round-{number}"
        print(f"== round {number}: the engineer writes a candidate", flush=True)
        workspace = round_dir / "engineer"
        candidate = prepare_engineer(workspace, best_dir, tasks, best_results, holdout, rounds)
        entry = {"round": number}
        ok, problem = run_engineer(opts, workspace)
        if ok:
            if problem:
                entry["note"] = problem
                print(f"round {number}: {problem}", flush=True)
            problem = validate(candidate, tasks, opts.sandbox)
        if problem:
            entry.update(verdict="rejected", reason=problem)
            print(f"round {number}: rejected: {problem}", flush=True)
        else:
            frozen = round_dir / "candidate"
            shutil.copytree(candidate, frozen)
            print(f"== round {number}: running the suite with the candidate", flush=True)
            results = evaluate(opts, tasks, frozen, round_dir / "results.json")
            candidate_score = score(results, holdout)
            entry["score"] = candidate_score
            if better(candidate_score, best_score):
                entry["verdict"] = "accepted"
                best_dir, best_results, best_score = frozen, results, candidate_score
                shutil.rmtree(out / "best", ignore_errors=True)
                shutil.copytree(frozen, out / "best")
            else:
                entry["verdict"] = "not better"
                entry["reason"] = (
                    f"{candidate_score['passes']} passes (holdout {candidate_score['holdout_passes']}) vs "
                    f"best {best_score['passes']} (holdout {best_score['holdout_passes']})"
                )
            print(f"round {number}: {entry['verdict']} ({candidate_score['passes']}/{candidate_score['runs']})", flush=True)
        entry["minutes"] = round((time.monotonic() - started) / 60, 1)
        (round_dir / "verdict.json").write_text(json.dumps(entry, indent=2) + "\n", encoding="utf-8")
        rounds.append(entry)

    report = {
        "created": stamp, "model": opts.model, "engineer_model": opts.engineer_model,
        "repeat": opts.repeat, "holdout": sorted(holdout), "sandbox": opts.sandbox,
        "baseline": baseline_score, "best": best_score,
        "best_harness": str(out / "best") if (out / "best").is_dir() else (str(best_dir) if best_dir else None),
        "rounds": rounds,
    }
    (out / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"\nbaseline {baseline_score['passes']}/{baseline_score['runs']} -> best {best_score['passes']}/{best_score['runs']}")
    for entry in rounds:
        print(f"  round {entry['round']}: {entry['verdict']}" + (f" ({entry['reason']})" if entry.get("reason") else ""))
    print(f"best harness: {report['best_harness'] or 'none (no candidate beat the baseline)'}")
    print(f"report: {out / 'report.json'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
