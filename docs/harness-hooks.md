# Harness hooks

claw's turn has four points where a *harness*, rather than the model, can
steer it. Each is an optional executable in one directory, so a candidate
harness is just a directory: an optimizer (or you) can write one, run the
task suite with it (`scripts/run-evals.py --harness DIR`), and keep it only
if more tasks pass. Nothing has to be rebuilt.

This is step 2 of the harness-optimization plan in `TODO.md`; step 1 is the
task suite in `evals/`, and `scripts/optimize-harness.py` has a model write
and test candidate harnesses automatically (`evals/README.md`).

## Turning it on

| Setting | Meaning |
|---|---|
| `CLAW_HARNESS_DIR` | the harness directory (wins over the setting) |
| `harnessDir` in `~/.claw/settings.json` | the same, for every session (user settings only: a project's `.claw.json` can't set it, so a cloned repo can't run code through it) |
| `CLAW_HARNESS_TIMEOUT_MS` | how long a hook may take (default 10000) |
| `CLAW_HARNESS_LOG` | a JSON-lines file recording every call: `stage`, `input`, `answer`, `error`, `ms` |

Sub-agents (`Agent`) run with the same harness.

## The four stages

Each hook gets one JSON object on stdin, with `stage` and `cwd` plus the
fields below, and prints one JSON object (or nothing, meaning "no opinion").

| Executable | Runs | Gets | May answer |
|---|---|---|---|
| `init_context` | once per turn, before the first request | `prompt` | `{"context": text}`: sent with the prompt as `[harness context]` |
| `hint` | before every model request (sub-agents and child threads too) | `thread`, `request` (number in the turn), `last_calls` (`[{name, input}]`), `last_results` (`[{output, is_error}]`) | `{"hint": text}`: added to that request as `[harness hint]` |
| `check_action` | before each tool call is authorized | `thread`, `tool`, `input` | `{"decision": "allow"}`, `{"decision": "deny", "reason": text}`, or `{"decision": "rewrite", "input": {...}}` |
| `recover` | after each tool call returns | `thread`, `tool`, `input`, `output` (first 16k chars), `is_error` | `{"note": text}`: appended to the result as `[harness] text` |

Context and hints reach the model for that turn or request only; they are
not saved in the session, so a harness can't grow the conversation. Texts
over 8000 characters are cut.

A rewritten call is then authorized like any other (permission mode,
approvals, PreToolUse hooks already ran on the original), so a harness can't
widen what claw may do. A denied call reaches the model as an error result
("the harness refused this call: …").

## Running untrusted harnesses

A harness is code. `scripts/run-evals.py --harness DIR` therefore runs claw
(and with it every hook) under bubblewrap by default: read-only filesystem,
a throwaway overlay over `~/.claw`, a private `/tmp`, and only the task's
scratch directory writable (see `evals/README.md`). Setting
`CLAW_HARNESS_DIR` for your own sessions runs the hooks unconfined, with
claw's own permissions; use it only for harnesses you have read.

## Failure is cheap

A hook that exits non-zero, times out, or prints something other than a
JSON object is skipped with a dim warning, and the turn goes on as if it
weren't there. A broken candidate harness loses task success; it never
breaks a turn.

## Example

`evals/harness/example/` has one of each (Python, stdlib only): a file map
as context, a hint after a run of failed calls, a veto on `git push` and
history rewrites plus a path for path-less greps, and a note after a failing
test run.

```sh
scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored          # baseline
scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored \
    --harness evals/harness/example --baseline evals/results/<baseline>.json
```

The results file records the harness and, per run, how often each hook ran
(`harness_calls`).

## Where it lives

`rust/crates/claw-engine/src/harness.rs` (the protocol); `tools.rs`
(`ToolHost::run`: `check_action` after PreToolUse hooks and before the
permission check, `recover` after PostToolUse hooks and the turn guards);
`provider.rs` (`ClawPrompt::invoke_model`: `hint`); `engine.rs`
(`init_context`, added to the turn like an attachment).
