# claw task suite

Small, self-checking coding tasks for measuring claw end to end: a model,
a prompt change or a harness change either makes more of them pass (or
pass faster) or it doesn't. This is the "repeatable task suite with
automatic pass/fail checks" the harness-optimization plan in `TODO.md`
starts from.

```sh
scripts/run-evals.py --self-test                       # the checks are sound
scripts/run-evals.py --model local/cybertiel-35b-a3b   # run every task
scripts/run-evals.py --repeat 3 --only rename          # flaky? run it more
scripts/run-evals.py --harness evals/harness/example   # a candidate harness
scripts/run-evals.py --claw rust/target/release/claw \
    --baseline evals/results/<before>.json --fail-on-regression
```

Each run writes `evals/results/<time>-<model>.json` (git-ignored): per run
pass/fail, seconds, model replies, tool calls, tokens, claw's error and the
check's output. `--keep` keeps the scratch directories for a look at what
the model did.

## A task

`evals/tasks/<name>/`:

| Path | What |
|---|---|
| `task.json` | `prompt`, `check` (shell, run in the scratch dir; exit 0 = pass), optional `timeout_secs`, `permission_mode` (default `workspace-write`), `skills` (tags) |
| `workspace/` | the project claw starts in; copied to a scratch dir and committed to a fresh git repo |
| `check/` | hidden tests, copied to `.eval_check/` only after claw finishes |
| `solution/` | a reference solution laid over the workspace by `--self-test` |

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
