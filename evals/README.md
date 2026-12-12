# claw task suite

Small, self-checking coding tasks for measuring claw end to end: a model,
a prompt change or a harness change either makes more of them pass (or
pass faster) or it doesn't. This is the "repeatable task suite with
automatic pass/fail checks" the harness-optimization plan in `TODO.md`
starts from.

```sh
scripts/run-evals.py --self-test                       # the checks are sound
scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored  # run every task
scripts/run-evals.py --repeat 3 --only rename          # flaky? run it more
scripts/run-evals.py --harness evals/harness/example   # a candidate harness
scripts/run-evals.py --agent opencode --model opencode-go/kimi-k3  # OpenCode on the same tasks
scripts/run-evals.py --claw rust/target/release/claw \
    --baseline evals/results/<before>.json --fail-on-regression
scripts/run-evals.py --trend --only rename --model cybertiel  # a task over time
```

Each run writes `evals/results/<time>-<model>.json` (git-ignored): per run
pass/fail, seconds, model replies, tool calls, tokens, claw's error and the
check's output. `--keep` keeps the scratch directories for a look at what
the model did.

Nearly every task passes on a good model, so the report also gives each
task's median time and tool calls and its tokens. Against `--baseline` a task
that got more than 1.5 times slower, or needs 1.5 times the tool calls, is
marked (`slower`, `more calls`) beside any change in pass rate; only a lower
pass rate counts for `--fail-on-regression`. `--trend` runs nothing: it lists
each task across every results file in `--out`, oldest first.

`--agent opencode` runs OpenCode instead, confined to the scratch directory
and its own data, so the two can be compared on one model. The tasks that
continue a claw session are skipped. Input tokens leave out cached ones for
both.

## A task

`evals/tasks/<name>/`:

| Path | What |
|---|---|
| `task.json` | `prompt`, `check` (shell, run in the scratch dir; exit 0 = pass), optional `timeout_secs`, `permission_mode` (default `workspace-write`), `skills` (tags) |
| `workspace/` | the project claw starts in; copied to a scratch dir and committed to a fresh git repo |
| `check/` | hidden tests, copied to `.eval_check/` only after claw finishes |
| `solution/` | a reference solution laid over the workspace by `--self-test` |
| `solution.sh` | optional, run in the scratch dir after `solution/` (a solution that moves or deletes files) |
| `session.jsonl` | optional: an earlier conversation in claw's session format (`{{WORKSPACE}}` becomes the scratch dir); the run continues it like a resumed session (`CLAW_BACKGROUND_SESSION`) |
| `solution_message.txt` | optional: the reference final answer for `--self-test`; every check can read the model's final answer at `.eval_check/final_message.txt` |

## Sandbox

With `--harness` (or `--sandbox on`), each claw run, and so every hook it
starts, runs under bubblewrap: the whole filesystem read-only (home and
projects included), claw's config home (`~/.claw`) as a throwaway overlay
so sessions and state can be written but vanish afterwards, a private
`/tmp`, and only the task's scratch directory really writable. The network
is shared (the model server must be reachable). The checks run outside,
after claw is done. `--sandbox off` runs a harness unconfined; `--sandbox
on` confines runs without one too. Results record `"sandbox"`.

`--self-test` requires every check to fail on the untouched workspace and
pass on `solution/`; `python -m unittest tests.test_run_evals` runs it, and
the whole pipeline with a fake claw. Add tasks whose check a correct
solution can't miss and a wrong one can't pass, and keep them small: a
local model takes minutes per task.

## Optimizing the harness

`scripts/optimize-harness.py` closes the loop (step 4 in `TODO.md`):

```sh
scripts/optimize-harness.py --model local/qwen4-35b-a3b-uncensored \
    --rounds 3 --repeat 2 --holdout csv-answer [--engineer-model <stronger model>]
```

1. The suite runs with the starting harness (none, or `--start DIR`): the
   baseline and current best.
2. Each round an engineer, claw itself with `--engineer-model`, in a
   sandboxed workspace, reads the hook protocol, the failed runs (prompt,
   tool calls, final answer, check output), the earlier rounds and the
   best harness, and writes a candidate into `candidate/`.
3. The candidate is rejected if it has no hook, is over 200 KB, names a
   task, `.eval_check`, `evals/tasks` or `solution/`, or a hook fails,
   hangs, prints non-JSON or answers outside the hook contract (a `hint`
   that is not text, a `rewrite` without an `input` object) on one of its
   sample inputs: several per hook, a turn's first request (no calls yet)
   among them.
4. The suite runs with the candidate. It becomes the best when it passes
   more runs (or as many in under 90% of the time) and no fewer runs of
   the `--holdout` tasks, whose failures the engineer never sees.

Output in `evals/optimize/<time>/` (git-ignored): `baseline.json`,
`round-N/` (engineer workspace with its reply, frozen candidate,
`results.json`, `verdict.json`), `best/` and `report.json`. Every claw run
and hook is sandboxed (`--sandbox off` to opt out). Six tasks are few:
with `--repeat 1` one lucky run decides a round, so use `--repeat 2` or
more, and grow the suite before trusting a winner.

## Finding new tasks

`scripts/mine-sessions.py` scans your claw sessions (every workspace in
`~/.claw/workspaces.txt`) and ranks the turns that went wrong: tool error
streaks, repeated calls, claw's loop and repeat guards, cut-off replies, no
final answer, very long turns, and a next prompt that interrupts or
complains. `--out evals/mined/report.md` (git-ignored: sessions hold
private data) writes the report. Turning a turn into a task is manual:
rebuild the situation in a `workspace/` without private content, write a
check the observed failure doesn't pass, and a solution.

The tasks added on 2026-11-24 come from what it found: a failing command
retried in a loop (`build-recover`), an option added through config,
validation and output (`config-option-feature`), "inspect, don't extract"
(`archive-inspect`), multi-step extraction (`organize-and-extract`), plus
precise data work (`log-analysis`) and two interacting bugs
(`two-bug-fix`).

First run of the six new tasks (2026-11-24, `local/cybertiel-35b-a3b`,
sandboxed, one run each): all passed, in 267-431 s. On this suite the local
model rarely fails, so for now the measurable differences between harnesses
are time and tokens; tasks it fails need longer horizons or larger code
bases.

