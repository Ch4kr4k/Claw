# Claw Code release notes

## Unreleased

- Slash commands typed without their argument open a menu (`/effort`, `/permissions`, `/mcp`, `/plugins`, `/skills`, `/rewind`, `/session`, `/config`, `/help`, …) instead of printing usage.
- A slash command that fails no longer ends the session.
- `/login` can sign in to an OpenCode Console account in the browser, filters long model lists as you type, and switches to the chosen model at once; `/logout` forgets the account.
- OpenCode is one provider, `opencode/<model>`: models in your Go subscription use it, others your balance. `/model` lists what your workspace can use, including the GPT, Grok, Claude, Gemini and SubQ models; GPT, Grok, Muse and SubQ go through the Responses API.
- `/usage` draws graphs: context per model call, and tokens per day and per model over the last 14 days.
- Costs are real: `/usage`, `/cost`, `/stats`, `/status` and the JSON output use the model's list price, and say when a model is local, in your Go plan, or has no known price (`null` in JSON) instead of pricing it as Claude.
- A usage limit that lasts longer than 30 seconds (an OpenCode Go allowance, for example) is reported at once, or the fallback model takes over; claw used to wait in silence until its stall timer ended the turn.
- A local model taking over as the fallback gets the time local models get to read their first prompt, not a cloud model's 60 seconds.
- `claw -p` fails (exit code 1, and an error in JSON) when the model's request failed, instead of printing an empty answer.
- The start screen no longer says "never asks" when `bashApproval` still asks before destructive commands.
- Every model call is kept in `~/.claw/usage.jsonl` (token counts only), which the graphs read.
- Models get their reasoning back between the steps of a turn again (local Qwen, Kimi, GLM, MiniMax, DeepSeek, …): the engine library dropped it, so they planned anew after every tool call. GPT, Grok, Muse and SubQ now get theirs too, as Responses reasoning items.
- Opening claw in a project with unapproved settings asks about them once instead of printing a warning every time.
- Added editable slash-command settings, permission rules, automatic memory controls, and sandbox toggles.
- Added MCP server enable/disable and connection refresh commands.
- Added local artifact discovery and reference prompts for designs, slides, diagrams, plugin authoring, and Anthropic API work.
- Added Rust memory diagnostics, editor launch, and VS Code/Cursor terminal setup commands.
- Added Claude Code style diffs: edits show `Added N lines, removed M lines` and numbered, syntax-coloured lines on full-width red/green rows; write and edit tools now report real hunks with context (Myers diff) instead of the whole file.
- Added the tools Monitor, EnterWorktree/ExitWorktree, ScheduleWakeup (self-paced `/loop`), ListAgents, SendMessage (resumes this session's sub-agents), PushNotification, ReportFindings, SendFeedback (local drafts), SendUserFile, EndConversation and WaitForMcpServers.
- The LSP tool now runs real language servers (rust-analyzer, pyright, typescript-language-server, gopls, clangd, …; `lspServers` in settings for others) instead of returning a placeholder.
- CronCreate tasks now run: in-session cron schedules (local time) fire as turns when the prompt is idle; TaskOutput/TaskStop also reach background shells and monitors.
- Added `/fast`, `/login`, `/logout`, `/auto-mode-setup`, `/schedule` (crontab routines running `claw -p`), `/ultrareview` and `/autofix-pr`; `/ultraplan` now runs a planning turn and writes `.claw/plans/<task>.md`.
- Clicking the "Jump to bottom" hint now jumps to the end, like Ctrl+End.
- Added the diff panel (full-screen, at least 110 columns): uncommitted changes right of the conversation, with its own scrolling and ✕; `/diffpanel [on|off]`, `CLAW_DIFF_PANEL=0`. Narrower windows show a dismissible "Resize your terminal" notice.
- Fixed context-window recovery: it now continues the failed request instead of sending the prompt again (which redid the same work and overflowed every round), cuts oversized tool results (scaled to the model's window; `CLAW_OVERFLOW_TOOL_RESULT_CHARS` / `overflowToolResultChars` override), skips rounds that change nothing, and reads llama.cpp's window size correctly. Its cut uses `CLAW_CONTEXT_WINDOW` for `local/` models.
- Fixed Esc stopping working for the rest of a turn after a signal (Ctrl+C, a window resize) interrupted the key watcher's read.

This file records Claw changes. It is not the Anthropic Claude Code changelog.
