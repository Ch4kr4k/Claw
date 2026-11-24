#!/usr/bin/env python3
"""Finds claw turns that went wrong, as raw material for new eval tasks.

Scans the session files of every workspace claw has recorded
(~/.claw/workspaces.txt, plus ~/.claw/sessions), splits them into turns
(a user prompt and everything up to the next one) and scores each turn on
signs of failure:

  tool errors (and runs of them), the same call repeated, claw's own guard
  notes (a loop stopped, a repeated call blocked, a reply cut off), a turn
  with no answer at the end, very long turns, and a next prompt that
  sounds like a complaint ("still broken", "that's wrong", "try again").

The report ranks them, with the prompt, the signals, the tail of what the
model did and what the user said next. Turning one into a task is manual:
copy the relevant files into evals/tasks/<name>/workspace, write a check
that the right result passes and the observed failure doesn't, and a
reference solution (scripts/run-evals.py --self-test verifies the pair).

  scripts/mine-sessions.py                    # top 20, Markdown on stdout
  scripts/mine-sessions.py --top 50 --since 30 --out evals/mined/report.md
  scripts/mine-sessions.py --json             # every scored turn

Sessions can hold private data: the report stays local (evals/mined/ is
git-ignored).
"""

import argparse
import json
import re
import sys
import time
from pathlib import Path

CONFIG_HOME = Path.home() / ".claw"

GUARD_MARKERS = {
    "loop_stopped": re.compile(r"kept repeating|stuck repeating|stopped: the model", re.I),
    "blocked_repeat": re.compile(r"blocked as a repeat|already ran this exact call|same call again", re.I),
    "cut_off": re.compile(r"cut off|output limit|max_tokens", re.I),
    "context_full": re.compile(r"context window|too large for the model|compacted", re.I),
    "permission_denied": re.compile(r"permission denied|requires approval|denied by|refused this call", re.I),
}
COMPLAINT = re.compile(
    r"\b(still (not|broken|fails?|failing|wrong|doesn'?t)|doesn'?t work|not working|didn'?t work|"
    r"that'?s wrong|wrong|broken|try again|again\b|you (forgot|missed|broke)|why (did|is|isn'?t)|"
    r"no that|not what i)\b",
    re.I,
)
INTERRUPTED = re.compile(r"^\[Request interrupted by user", re.I)
REMINDER = re.compile(r"<system-reminder>.*?</system-reminder>", re.S)
INTERNAL_PROMPT = re.compile(r"^(Reflect on this session|Summarize|Write a title)", re.I)
TRIVIAL_PROMPT = re.compile(r"^\s*(hi|hello|hey|thanks?|thank you|ok(ay)?|yes|no|continue|go on)\W*$", re.I)


def session_files(since_days):
    roots = {CONFIG_HOME / "sessions"}
    listing = CONFIG_HOME / "workspaces.txt"
    if listing.is_file():
        for line in listing.read_text(encoding="utf-8", errors="replace").splitlines():
            line = line.strip()
            if line and not line.startswith("/tmp"):
                roots.add(Path(line) / ".claw" / "sessions")
    cutoff = time.time() - since_days * 86400 if since_days else 0
    files = set()
    for root in roots:
        if root.is_dir():
            for path in root.rglob("*.jsonl"):
                try:
                    if path.stat().st_mtime >= cutoff:
                        files.add(path.resolve())
                except OSError:
                    continue
    return sorted(files)


def read_session(path):
    meta, messages = {}, []
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return meta, messages
    for line in lines:
        try:
            record = json.loads(line)
        except ValueError:
            continue
        if record.get("type") == "session_meta":
            meta = record
        elif record.get("type") == "message" and isinstance(record.get("message"), dict):
            messages.append(record["message"])
    return meta, messages


def user_text(message):
    if message.get("role") != "user":
        return None
    texts = [block.get("text", "") for block in message.get("blocks", []) if block.get("type") == "text"]
    # claw's injected reminders (time, context) are not what the user asked.
    return REMINDER.sub("", "\n".join(texts)).strip() or None


def turns(messages):
    """(prompt, messages of the turn) for each user prompt."""
    current = None
    for message in messages:
        prompt = user_text(message)
        if prompt is not None:
            if current:
                yield current
            current = (prompt, [])
        elif current:
            current[1].append(message)
    if current:
        yield current


def score_turn(prompt, body, next_prompt):
    calls, results, texts = [], [], []
    for message in body:
        for block in message.get("blocks", []):
            kind = block.get("type")
            if kind == "tool_use":
                calls.append((block.get("name", "?"), json.dumps(block.get("input"), sort_keys=True)[:400]))
            elif kind == "tool_result":
                results.append(block)
            elif kind == "text" and message.get("role") == "assistant":
                texts.append(block.get("text", ""))
    signals = {}
    errors = [result for result in results if result.get("is_error")]
    if errors:
        signals["tool_errors"] = len(errors)
    streak = longest = 0
    for result in results:
        streak = streak + 1 if result.get("is_error") else 0
        longest = max(longest, streak)
    if longest >= 3:
        signals["error_streak"] = longest
    counts = {}
    for call in calls:
        counts[call] = counts.get(call, 0) + 1
    repeated = max(counts.values(), default=0)
    if repeated >= 3:
        signals["repeated_call"] = repeated
    haystack = "\n".join([*(str(result.get("output", ""))[:2000] for result in results), *texts])
    for name, pattern in GUARD_MARKERS.items():
        hits = len(pattern.findall(haystack))
        if hits:
            signals[name] = hits
    final = texts[-1].strip() if texts else ""
    if calls and not final:
        signals["no_final_answer"] = 1
    if len(calls) >= 40:
        signals["long_turn"] = len(calls)
    if next_prompt and INTERRUPTED.match(next_prompt):
        signals["user_interrupted"] = 1
    elif next_prompt and COMPLAINT.search(next_prompt):
        signals["user_complained"] = 1
    weights = {
        "tool_errors": 1, "error_streak": 3, "repeated_call": 3, "loop_stopped": 6,
        "blocked_repeat": 4, "cut_off": 2, "context_full": 2, "permission_denied": 1,
        "no_final_answer": 4, "long_turn": 2, "user_complained": 8, "user_interrupted": 6,
    }
    score = sum(weights[name] * min(value, 5) for name, value in signals.items())
    return {
        "score": score,
        "signals": signals,
        "tool_calls": len(calls),
        "trace": [f"{name}: {args[:160]}" for name, args in calls[-12:]],
        "final": final[-600:],
    }


def mine(files, min_score):
    found = []
    seen = set()
    for path in files:
        meta, messages = read_session(path)
        session_turns = list(turns(messages))
        for index, (prompt, body) in enumerate(session_turns):
            if TRIVIAL_PROMPT.match(prompt) or INTERNAL_PROMPT.match(prompt) or INTERRUPTED.match(prompt) or not body:
                continue
            next_prompt = session_turns[index + 1][0] if index + 1 < len(session_turns) else None
            turn = score_turn(prompt, body, next_prompt)
            if turn["score"] < min_score:
                continue
            # Rotated session files (.rot-*) repeat the turns they held.
            key = (meta.get("workspace_root"), prompt, tuple(turn["trace"]))
            if key in seen:
                continue
            seen.add(key)
            turn.update(
                session=str(path),
                workspace=meta.get("workspace_root"),
                model=meta.get("model"),
                turn=index + 1,
                prompt=prompt[:800],
                next_prompt=(next_prompt or "")[:400],
            )
            found.append(turn)
    found.sort(key=lambda turn: turn["score"], reverse=True)
    return found


def markdown(found, files, top):
    lines = [
        "# Turns that went wrong",
        "",
        f"{len(found)} scored turns in {len(files)} session files; the top {min(top, len(found))}.",
        "",
    ]
    for rank, turn in enumerate(found[:top], 1):
        signals = ", ".join(f"{name} {value}" for name, value in turn["signals"].items())
        lines += [
            f"## {rank}. score {turn['score']}: {turn['prompt'].splitlines()[0][:100]}",
            "",
            f"- session: `{turn['session']}` (turn {turn['turn']})",
            f"- workspace: `{turn['workspace']}`, model: `{turn['model']}`",
            f"- signals: {signals}; {turn['tool_calls']} tool calls",
            "",
            "Prompt:",
            "```",
            turn["prompt"],
            "```",
            "Last calls:",
            "```",
            *turn["trace"],
            "```",
        ]
        if turn["final"]:
            lines += ["Final answer (end):", "```", turn["final"], "```"]
        if turn["next_prompt"]:
            lines += ["User next:", "```", turn["next_prompt"], "```"]
        lines.append("")
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--top", type=int, default=20)
    parser.add_argument("--since", type=int, help="only sessions changed in the last N days")
    parser.add_argument("--min-score", type=int, default=6)
    parser.add_argument("--json", action="store_true", help="every scored turn as JSON")
    parser.add_argument("--out", help="write the report here instead of stdout")
    parser.add_argument("--sessions", nargs="*", help="session files to read instead of discovering them")
    args = parser.parse_args(argv)
    files = [Path(path) for path in args.sessions] if args.sessions else session_files(args.since)
    found = mine(files, args.min_score)
    text = json.dumps(found, indent=2) if args.json else markdown(found, files, args.top)
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(text + "\n", encoding="utf-8")
        print(f"{len(found)} turns scored; report: {args.out}")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
