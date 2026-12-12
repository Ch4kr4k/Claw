#!/usr/bin/env python3
"""Runs claw on the task suite in evals/tasks and scores it.

Each task is a directory with:

  task.json   {"prompt": ..., "check": shell command, optional "timeout_secs",
               "permission_mode" (default workspace-write), "skills": [...]}
  workspace/  the project claw starts in (copied to a scratch directory and
              committed to a fresh git repository first)
  check/      hidden files the check uses; copied to .eval_check/ only after
              claw has finished, so the model never sees them
  solution/   a reference solution laid over the workspace (for --self-test)
  solution.sh optional: run in the scratch dir after solution/ (for a
              solution that moves or deletes files)
  session.jsonl optional: an earlier conversation (claw's session format,
              `{{WORKSPACE}}` replaced by the scratch dir) that the run
              continues, as a resumed session does

A task passes when its check exits 0 in the scratch directory.

  scripts/run-evals.py                          # every task, claw from PATH
  scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored --repeat 3
  scripts/run-evals.py --only rename --keep     # keep the scratch dirs
  scripts/run-evals.py --baseline evals/results/<earlier>.json
  scripts/run-evals.py --harness evals/harness/example   # a candidate
                                                # harness (docs/harness-hooks.md),
                                                # sandboxed (--sandbox auto)
  scripts/run-evals.py --agent opencode --model opencode-go/kimi-k3
                                                # the same tasks with OpenCode
  scripts/run-evals.py --self-test              # checks fail on the
                                                # workspace, pass on solution/

Results go to evals/results/<UTC time>-<model>.json (git-ignored).
"""

import argparse
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TASKS = ROOT / "evals" / "tasks"
RESULTS = ROOT / "evals" / "results"
CHECK_DIR = ".eval_check"
CHECK_TIMEOUT = 120


def load_tasks(tasks_dir, only=None):
    tasks = []
    for path in sorted(Path(tasks_dir).iterdir()):
        spec_path = path / "task.json"
        if not spec_path.is_file():
            continue
        if only and not any(pattern in path.name for pattern in only):
            continue
        spec = json.loads(spec_path.read_text(encoding="utf-8"))
        for key in ("prompt", "check"):
            if not isinstance(spec.get(key), str) or not spec[key].strip():
                raise SystemExit(f"{spec_path}: `{key}` must be a non-empty string")
        spec["name"] = path.name
        spec["dir"] = path
        tasks.append(spec)
    return tasks


def git(cwd, *args):
    subprocess.run(
        ["git", "-c", "user.name=eval", "-c", "user.email=eval@localhost", *args],
        cwd=cwd,
        check=True,
        capture_output=True,
    )


def prepare(task, root):
    """A scratch copy of the task's workspace, committed to a new repo."""
    work = Path(tempfile.mkdtemp(prefix=f"claw-eval-{task['name']}-", dir=root))
    workspace = task["dir"] / "workspace"
    if workspace.is_dir():
        shutil.copytree(workspace, work, dirs_exist_ok=True)
    git(work, "init", "-q")
    git(work, "add", "-A")
    git(work, "commit", "-q", "--allow-empty", "-m", "task start")
    return work


def run_check(task, work, final_message=""):
    hidden = task["dir"] / "check"
    if hidden.is_dir():
        shutil.copytree(hidden, work / CHECK_DIR, dirs_exist_ok=True)
    # The model's answer, for checks about what it told the user.
    (work / CHECK_DIR).mkdir(exist_ok=True)
    (work / CHECK_DIR / "final_message.txt").write_text(final_message, encoding="utf-8")
    try:
        done = subprocess.run(
            ["sh", "-c", task["check"]],
            cwd=work,
            capture_output=True,
            text=True,
            timeout=CHECK_TIMEOUT,
        )
    except subprocess.TimeoutExpired:
        return False, f"check timed out after {CHECK_TIMEOUT}s"
    output = (done.stdout + done.stderr).strip()
    return done.returncode == 0, output[-2000:]


def last_json_object(text):
    """The last top-level JSON object printed (claw may print notes first)."""
    decoder = json.JSONDecoder()
    found = None
    index = text.find("{")
    while index != -1:
        try:
            value, end = decoder.raw_decode(text, index)
        except ValueError:
            index = text.find("{", index + 1)
            continue
        if isinstance(value, dict):
            found = value
        index = text.find("{", end)
    return found


def claw_config_home():
    configured = os.environ.get("CLAW_CONFIG_HOME")
    if configured:
        return Path(configured)
    return Path.home() / ".claw"


def sandbox_command(command, work, readable, writable):
    """`command` under bubblewrap: the whole filesystem read-only (your home
    and projects included), claw's config home as a throwaway overlay (claw
    can write sessions and state there; nothing survives the run), a private
    /tmp, and only `work` plus `writable` files really writable. The network
    is shared, so the model server stays reachable. `readable` are paths
    under /tmp that must stay visible (the private /tmp hides the rest)."""
    prefix = [
        "bwrap", "--die-with-parent", "--unshare-pid", "--unshare-ipc", "--unshare-uts",
        "--ro-bind", "/", "/",
        "--dev", "/dev",
        "--proc", "/proc",
    ]
    config_home = claw_config_home()
    if config_home.is_dir():
        prefix += ["--overlay-src", str(config_home), "--tmp-overlay", str(config_home)]
    prefix += ["--tmpfs", "/tmp"]
    for path in readable:
        prefix += ["--ro-bind", str(path), str(path)]
    for path in [work, *writable]:
        prefix += ["--bind", str(path), str(path)]
    prefix += ["--setenv", "TMPDIR", "/tmp", "--chdir", str(work), "--"]
    return prefix + command


def run_claw(args, task, work):
    command = [args.claw, "--permission-mode", task.get("permission_mode", "workspace-write")]
    if args.model:
        command += ["--model", args.model]
    command += ["--output-format", "json", "prompt", task["prompt"]]
    timeout = int(task.get("timeout_secs", args.timeout))
    env = dict(os.environ)
    env.pop("CLAW_BACKGROUND_SESSION", None)
    history = task["dir"] / "session.jsonl"
    if history.is_file():
        # claw's prompt mode continues the session this names (the
        # mechanism /background uses).
        seeded = work / ".claw" / "eval-history.jsonl"
        seeded.parent.mkdir(parents=True, exist_ok=True)
        seeded.write_text(
            history.read_text(encoding="utf-8").replace("{{WORKSPACE}}", str(work)),
            encoding="utf-8",
        )
        env["CLAW_BACKGROUND_SESSION"] = str(seeded)
    # Only the harness asked for: a run without --harness has none, even
    # when the shell running this script set one.
    env.pop("CLAW_HARNESS_DIR", None)
    harness_log = work.parent / f"{work.name}.harness.jsonl"
    if args.harness:
        env["CLAW_HARNESS_DIR"] = args.harness
        env["CLAW_HARNESS_LOG"] = str(harness_log)
    if args.sandbox:
        # claw writes the log itself, from inside the sandbox.
        harness_log.touch()
        readable = [Path(args.claw)] + ([Path(args.harness)] if args.harness else [])
        command = sandbox_command(
            command,
            work,
            readable=[path for path in readable if str(path).startswith("/tmp/")],
            writable=[harness_log] if args.harness else [],
        )
    started = time.monotonic()
    try:
        done = subprocess.run(
            command,
            env=env,
            cwd=work,
            capture_output=True,
            text=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
        )
        returncode, stdout, stderr = done.returncode, done.stdout, done.stderr
    except subprocess.TimeoutExpired as error:
        returncode = None
        stdout = error.stdout.decode() if isinstance(error.stdout, bytes) else (error.stdout or "")
        stderr = f"timed out after {timeout}s"
    seconds = round(time.monotonic() - started, 1)
    report = last_json_object(stdout) or {}
    usage = report.get("usage") or {}
    hook_calls = {}
    if harness_log.is_file() and not args.harness:
        harness_log.unlink()
    if harness_log.is_file():
        for line in harness_log.read_text(encoding="utf-8").splitlines():
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            key = entry.get("stage", "?") + (" (error)" if entry.get("error") else "")
            hook_calls[key] = hook_calls.get(key, 0) + 1
        harness_log.unlink()
    return {
        "harness_calls": hook_calls,
        "claw_exit": returncode,
        "seconds": seconds,
        "iterations": report.get("iterations"),
        "tool_calls": len(report.get("tool_uses") or []),
        "input_tokens": usage.get("input_tokens"),
        "output_tokens": usage.get("output_tokens"),
        "model": report.get("model"),
        "claw_error": None if returncode == 0 else (stderr or stdout).strip()[-1000:],
        # What the model did, for reading failures (and the harness
        # optimizer): each call shortened, and the start of its answer.
        "trace": [
            f"{use.get('name')}: {str(use.get('input'))[:240]}"
            for use in (report.get("tool_uses") or [])[:60]
        ],
        "final_message": str(report.get("message") or "")[:4000],
    }


def opencode_command(args, task, work):
    """OpenCode on the task, answering its own permission questions. It runs
    with --auto, so bubblewrap keeps it to the scratch directory and its own
    data (which stays real: its sign-in is renewed there)."""
    command = [
        args.opencode, "run", "--standalone", "--auto", "--archived", "--format", "json",
        "--model", args.model, task["prompt"],
    ]
    home = Path.home()
    own = [
        home / ".local" / "share" / "opencode",
        home / ".local" / "state" / "opencode",
        home / ".cache" / "opencode",
        home / ".config" / "opencode",
    ]
    return sandbox_command(command, work, readable=[], writable=[path for path in own if path.is_dir()])


def run_opencode(args, task, work):
    timeout = int(task.get("timeout_secs", args.timeout))
    started = time.monotonic()
    try:
        done = subprocess.run(
            opencode_command(args, task, work),
            cwd=work,
            capture_output=True,
            text=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
        )
        returncode, stdout, stderr = done.returncode, done.stdout, done.stderr
    except subprocess.TimeoutExpired as error:
        returncode = None
        stdout = error.stdout.decode() if isinstance(error.stdout, bytes) else (error.stdout or "")
        stderr = f"timed out after {timeout}s"
    seconds = round(time.monotonic() - started, 1)
    return {
        "harness_calls": {},
        "claw_exit": returncode,
        "seconds": seconds,
        "model": args.model,
        "claw_error": None if returncode == 0 else (stderr or stdout).strip()[-1000:],
        **read_opencode_events(stdout),
    }


def read_opencode_events(stdout):
    """What `opencode run --format json` (an event per line) did, in the terms
    of claw's report. Its answer is the text after the last tool call."""
    steps = tokens_in = tokens_out = 0
    trace, answer = [], []
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        part = event.get("part") or {}
        if event.get("type") == "tool_use":
            trace.append(f"{part.get('tool')}: {str((part.get('state') or {}).get('input'))[:240]}")
            answer = []
        elif event.get("type") == "text":
            answer.append(part.get("text") or "")
        elif event.get("type") == "step_finish":
            steps += 1
            tokens = part.get("tokens") or {}
            tokens_in += tokens.get("input") or 0
            tokens_out += (tokens.get("output") or 0)
    return {
        "iterations": steps,
        "tool_calls": len(trace),
        "input_tokens": tokens_in,
        "output_tokens": tokens_out,
        "trace": trace[:60],
        "final_message": "\n".join(answer)[:4000],
    }


def run_task(args, task, attempt, root):
    work = prepare(task, root)
    try:
        result = {"task": task["name"], "attempt": attempt}
        run_agent = run_opencode if getattr(args, "agent", "claw") == "opencode" else run_claw
        result.update(run_agent(args, task, work))
        passed, check_output = run_check(task, work, result.get("final_message") or "")
        result["passed"] = passed
        result["check_output"] = check_output
        if args.keep:
            result["workdir"] = str(work)
        return result
    finally:
        if not args.keep:
            shutil.rmtree(work, ignore_errors=True)


def self_test(tasks, root):
    """Every check must fail on the untouched workspace and pass on the
    reference solution; returns the problems found."""
    problems = []
    for task in tasks:
        work = prepare(task, root)
        try:
            passed, _ = run_check(task, work)
            if passed:
                problems.append(f"{task['name']}: check passes without any change")
            shutil.rmtree(work / CHECK_DIR, ignore_errors=True)
            solution = task["dir"] / "solution"
            script = task["dir"] / "solution.sh"
            if not solution.is_dir() and not script.is_file():
                problems.append(f"{task['name']}: no solution/ or solution.sh to test the check with")
                continue
            if solution.is_dir():
                shutil.copytree(solution, work, dirs_exist_ok=True)
            if script.is_file():
                subprocess.run(["sh", str(script)], cwd=work, check=False, capture_output=True, timeout=120)
            message = task["dir"] / "solution_message.txt"
            message = message.read_text(encoding="utf-8") if message.is_file() else ""
            passed, output = run_check(task, work, message)
            if not passed:
                problems.append(f"{task['name']}: check fails on the solution:\n{output}")
        finally:
            shutil.rmtree(work, ignore_errors=True)
        print(f"  {task['name']}: {'ok' if not problems or not problems[-1].startswith(task['name']) else 'PROBLEM'}")
    return problems


def median(values):
    values = sorted(value for value in values if value is not None)
    return values[len(values) // 2] if values else None


def summarize(results):
    by_task = {}
    for result in results:
        by_task.setdefault(result["task"], []).append(result)
    rows = []
    for name, runs in sorted(by_task.items()):
        rows.append({
            "task": name,
            "passed": sum(run["passed"] for run in runs),
            "runs": len(runs),
            "median_seconds": median(run["seconds"] for run in runs),
            # Nearly every task passes: time, tool calls and tokens are
            # what tells two runs apart.
            "median_tool_calls": median(run.get("tool_calls") for run in runs),
            "input_tokens": sum(run.get("input_tokens") or 0 for run in runs),
            "output_tokens": sum(run["output_tokens"] or 0 for run in runs),
        })
    return rows


def baseline_rows(path):
    """The summary rows of an earlier results file, by task."""
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    return {row["task"]: row for row in data["summary"]}


def pass_rates(path):
    return {task: row["passed"] / row["runs"] for task, row in baseline_rows(path).items()}


# How much slower or busier than its baseline a task may get before the
# report says so (models vary run to run).
COST_MARGIN = 1.5


def cost_change(row, before):
    """`slower`, `more calls` and the like against `before`, or ""."""
    notes = []
    for key, word in (("median_seconds", "slower"), ("median_tool_calls", "more calls")):
        now, then = row.get(key), before.get(key)
        if now is not None and then and now > then * COST_MARGIN:
            notes.append(f"{word} ({then:g} -> {now:g})")
    return ", ".join(notes)


def print_report(rows, baseline=None):
    """Prints the table; returns the tasks that pass less often than in
    `baseline` (task -> its summary row there)."""
    width = max([len(row["task"]) for row in rows] + [4])
    print(f"\n{'task':<{width}}  pass   time  calls   in-tok  out-tok" + ("  vs baseline" if baseline else ""))
    total_pass = total_runs = 0
    regressions = []
    for row in rows:
        total_pass += row["passed"]
        total_runs += row["runs"]
        calls = row.get("median_tool_calls")
        line = (
            f"{row['task']:<{width}}  {row['passed']}/{row['runs']:<3} "
            f"{row['median_seconds']:>5.0f}s  {'-' if calls is None else calls:>5}  "
            f"{row.get('input_tokens', 0):>7}  {row['output_tokens']:>7}"
        )
        if baseline is not None:
            before = baseline.get(row["task"])
            now = row["passed"] / row["runs"]
            if before is None:
                line += "  new"
            else:
                then = before["passed"] / before["runs"]
                if now < then:
                    line += f"  WORSE ({then:.0%} -> {now:.0%})"
                    regressions.append(row["task"])
                elif now > then:
                    line += f"  better ({then:.0%} -> {now:.0%})"
                cost = cost_change(row, before)
                if cost:
                    line += f"  {cost}"
        print(line)
    rate = total_pass / total_runs if total_runs else 0.0
    print(f"\npassed {total_pass}/{total_runs} ({rate:.0%})")
    return regressions


def print_trend(out_dir, only=None, model=None):
    """Each task across the results files in `out_dir`, oldest first: pass
    rate, median time and tool calls per run, to see whether a change of
    claw or harness made a task faster or slower over time."""
    files = sorted(Path(out_dir).glob("*.json"))
    runs = []
    for path in files:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if model and model not in str(data.get("model")):
            continue
        # From the runs, so files written before a column existed have it.
        summary = summarize(data["results"]) if data.get("results") else data.get("summary", [])
        runs.append((data.get("created", path.stem)[:8], data.get("model"), {row["task"]: row for row in summary}))
    if not runs:
        print(f"no results files in {out_dir}" + (f" for model {model}" if model else ""))
        return 1
    tasks = sorted({task for _, _, rows in runs for task in rows if not only or any(word in task for word in only)})
    for task in tasks:
        print(f"\n{task}")
        for date, run_model, rows in runs:
            row = rows.get(task)
            if row is None:
                continue
            calls = row.get("median_tool_calls")
            print(
                f"  {date}  {row['passed']}/{row['runs']}  {row['median_seconds']:>5.0f}s  "
                f"{'-' if calls is None else calls:>3} calls  {run_model}"
            )
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--claw", default=os.environ.get("CLAW_BIN", "claw"), help="claw binary (default: claw on PATH, or $CLAW_BIN)")
    parser.add_argument("--agent", choices=["claw", "opencode"], default="claw", help="the agent to run (opencode needs --model and bubblewrap)")
    parser.add_argument("--opencode", default="opencode", help="opencode binary, for --agent opencode")
    parser.add_argument("--model", help="model to run (default: claw's own default)")
    parser.add_argument("--tasks", default=str(TASKS), help="task directory")
    parser.add_argument("--only", action="append", help="run tasks whose name contains this (repeatable)")
    parser.add_argument("--repeat", type=int, default=1, help="runs per task (models are not deterministic)")
    parser.add_argument("--timeout", type=int, default=900, help="seconds per claw run unless a task sets timeout_secs")
    parser.add_argument("--keep", action="store_true", help="keep the scratch directories")
    parser.add_argument("--baseline", help="an earlier results file to compare pass rates with")
    parser.add_argument(
        "--sandbox", choices=["auto", "on", "off"], default="auto",
        help="run claw under bubblewrap (read-only system and home, throwaway ~/.claw); "
             "auto = on with --harness, since a candidate harness is untrusted code",
    )
    parser.add_argument("--harness", help="a harness directory to run with (CLAW_HARNESS_DIR; see docs/harness-hooks.md)")
    parser.add_argument("--out", default=str(RESULTS), help="where results files go")
    parser.add_argument("--fail-on-regression", action="store_true", help="exit 1 when a task passes less often than in --baseline")
    parser.add_argument("--trend", action="store_true", help="show each task across the results files in --out (filter with --only, --model); no runs")
    parser.add_argument("--self-test", action="store_true", help="check the checks against workspace/ and solution/; no claw run")
    args = parser.parse_args(argv)
    if args.trend:
        return print_trend(args.out, args.only, args.model)

    # claw runs in each task's scratch directory: a relative path to it
    # (rust/target/debug/claw) must not be read from there.
    if os.sep in args.claw:
        args.claw = str(Path(args.claw).resolve())
    elif shutil.which(args.claw):
        args.claw = shutil.which(args.claw)
    if args.sandbox == "auto":
        args.sandbox = "on" if args.harness else "off"
    args.sandbox = args.sandbox == "on"
    if args.sandbox and shutil.which("bwrap") is None and not args.self_test:
        print("--sandbox needs bubblewrap (bwrap); install it or pass --sandbox off", file=sys.stderr)
        return 2
    if args.harness:
        if not Path(args.harness).is_dir():
            print(f"harness directory not found: {args.harness}", file=sys.stderr)
            return 2
        args.harness = str(Path(args.harness).resolve())
    tasks = load_tasks(args.tasks, args.only)
    if args.agent == "opencode" and not args.self_test:
        if not args.model or args.harness or shutil.which("bwrap") is None or shutil.which(args.opencode) is None:
            print("--agent opencode needs --model, opencode and bubblewrap (bwrap), and takes no --harness", file=sys.stderr)
            return 2
        args.opencode = shutil.which(args.opencode)
        # These continue a conversation in claw's session format.
        skipped = [task["name"] for task in tasks if (task["dir"] / "session.jsonl").is_file()]
        tasks = [task for task in tasks if task["name"] not in skipped]
        if skipped:
            print(f"skipped (claw sessions): {', '.join(skipped)}")
    if not tasks:
        print("no tasks found", file=sys.stderr)
        return 2
    scratch = Path(tempfile.mkdtemp(prefix="claw-evals-"))
    try:
        if args.self_test:
            print(f"self-test of {len(tasks)} task(s):")
            problems = self_test(tasks, scratch)
            for problem in problems:
                print(f"PROBLEM {problem}", file=sys.stderr)
            return 1 if problems else 0
        if args.agent == "claw" and shutil.which(args.claw) is None and not Path(args.claw).is_file():
            print(f"claw binary not found: {args.claw}", file=sys.stderr)
            return 2
    finally:
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)
    results = run_suite(args, tasks)
    rows = summarize(results)
    baseline = baseline_rows(args.baseline) if args.baseline else None
    regressions = print_report(rows, baseline)
    write_results(args, results, rows)
    return 1 if args.fail_on_regression and regressions else 0


def run_suite(args, tasks):
    """Every task `args.repeat` times; the results, in order. `args` needs
    claw, model, repeat, timeout, keep, harness and sandbox (resolved as
    `main` resolves them)."""
    scratch = Path(tempfile.mkdtemp(prefix="claw-evals-"))
    results = []
    try:
        for task in tasks:
            for attempt in range(1, args.repeat + 1):
                print(f"[{task['name']} #{attempt}] running…", flush=True)
                result = run_task(args, task, attempt, scratch)
                verdict = "pass" if result["passed"] else "FAIL"
                print(f"[{task['name']} #{attempt}] {verdict} in {result['seconds']}s", flush=True)
                results.append(result)
    finally:
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)
    return results


def write_results(args, results, rows, path=None):
    """Writes a results file (to `path`, or a new one in `args.out`)."""
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    model = results[0].get("model") or args.model or "default"
    agent = getattr(args, "agent", "claw")
    label = ("" if agent == "claw" else f"{agent}-") + model + (f"-{Path(args.harness).name}" if args.harness else "")
    if path is None:
        out = Path(args.out)
        out.mkdir(parents=True, exist_ok=True)
        name = f"{stamp}-{re.sub(r'[^A-Za-z0-9._-]+', '_', label)}"
        path = out / f"{name}.json"
        # Two runs in one second must not overwrite each other.
        number = 2
        while path.exists():
            path = out / f"{name}-{number}.json"
            number += 1
    path.write_text(json.dumps({
        "created": stamp,
        "agent": agent,
        "model": model,
        "claw": args.claw,
        "repeat": args.repeat,
        "harness": args.harness,
        "sandbox": args.sandbox,
        "summary": rows,
        "results": results,
    }, indent=2) + "\n", encoding="utf-8")
    print(f"results: {path}")
    return path


if __name__ == "__main__":
    sys.exit(main())
