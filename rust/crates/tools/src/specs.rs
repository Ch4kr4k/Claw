//! The built-in tools' specs (name, description, input schema, permission).

#[allow(clippy::wildcard_imports)]
use super::*;

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn mvp_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "bash",
            description: "Execute a shell command in the current workspace. `~` and $HOME are the user's real home directory. Output comes back as plain text ending with [exit code N]. Commands run without a terminal (stdin is closed), so use non-interactive flags: no `emerge --ask`, add `-y`/`--noconfirm` where a tool would prompt; claw asks the user itself before risky commands. Set run_in_background to true for long-running commands (servers, builds, watchers): it returns a job id at once, you are notified when the job exits, and BashOutput reads its output.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Timeout in MILLISECONDS (120000 = 2 minutes). Omit it unless the command may hang."
                    },
                    "description": { "type": "string" },
                    "run_in_background": { "type": "boolean" },
                    "dangerouslyDisableSandbox": { "type": "boolean", "description": "Request explicit approval to execute this exact command on the host outside the sandbox. Use for necessary host administration: sudo, su, doas and pkexec cannot gain root inside the sandbox, and only the workspace is writable there, so set it for commands that need root (installing or updating packages, editing /etc, system services). Never set it for package searches. Ordinary Bash approval does not grant host access." },
                    "namespaceRestrictions": { "type": "boolean" },
                    "isolateNetwork": { "type": "boolean" },
                    "filesystemMode": { "type": "string", "enum": ["off", "workspace-only", "allow-list"] },
                    "allowedMounts": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "BashOutput",
            description: "Read new output from a background shell job started with bash(run_in_background=true), plus its status. Optionally wait up to wait_seconds for output or exit.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "bash_id": { "type": "string", "description": "Job id returned by bash, e.g. bg1" },
                    "wait_seconds": { "type": "integer", "minimum": 0, "maximum": 120 }
                },
                "required": ["bash_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "KillShell",
            description: "Stop a background shell job (and its child processes) started with bash(run_in_background=true).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "shell_id": { "type": "string", "description": "Job id returned by bash, e.g. bg1" }
                },
                "required": ["shell_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "read_file",
            description: "Read a file from the workspace. Text files are returned as-is (use offset/limit for long files). Also reads documents as text: Excel and other spreadsheets (.xlsx/.xlsm/.xls/.xlsb/.ods) as tables with cell addresses (sheet, range like \"A1:D50\", formulas=true to show formulas), Word (.docx) and PowerPoint (.pptx) as markdown-style text, PDF by page (pages like \"1-10\"), and Jupyter notebooks (.ipynb) as cells with outputs.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 0, "description": "Line to start after (0 = from the top); a line number, not a character position" },
                    "limit": { "type": "integer", "minimum": 1, "description": "Number of lines to read" },
                    "sheet": { "type": "string", "description": "Spreadsheets: only this sheet" },
                    "range": { "type": "string", "description": "Spreadsheets: A1 range, e.g. A1:D50" },
                    "formulas": { "type": "boolean", "description": "Spreadsheets: append [=FORMULA] to formula cells" },
                    "pages": { "type": "string", "description": "PDF: page or range, e.g. 3 or 1-10 (default first 50)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "write_file",
            description: "Create a text file in the workspace, or replace one completely. To change part of an existing file use edit_file: it sends only the change, while rewriting resends the whole file and can drop code that was there. An existing file must be read with read_file first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "write_docx",
            description: "Create a Word document (.docx) from markdown: # headings, paragraphs, - bullets and 1. numbered lists (indent 2 spaces per level), **bold**, *italic*, `code`, [links](url), | tables |, ``` code blocks ```, > quotes and --- rules. Produces real Word styles (Title, Heading 1-6, List Paragraph). Overwrites the file if it exists (read it first).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "markdown": { "type": "string", "description": "Document content in markdown" },
                    "title": { "type": "string", "description": "Optional document title (Title style, before the content)" },
                    "page_size": { "type": "string", "enum": ["A4", "Letter"], "description": "Default A4" }
                },
                "required": ["path", "markdown"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "write_pptx",
            description: "Create a PowerPoint deck (.pptx, 16:9). Optional title slide (title/subtitle), then content slides with a title and any of: bullets (prefix with 2 spaces per sub-level; **bold** spans allowed), a table (table_headers + table_rows), and an image (path to png/jpg/gif). Keep bullets short (max ~6 per slide). Overwrites the file if it exists (read it first).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "title": { "type": "string", "description": "Title slide heading (omit for no title slide)" },
                    "subtitle": { "type": "string" },
                    "slides": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": { "type": "string" },
                                "bullets": { "type": "array", "items": { "type": "string" } },
                                "table_headers": { "type": "array", "items": { "type": "string" } },
                                "table_rows": { "type": "array", "items": { "type": "array", "items": { "type": "string" } } },
                                "image": { "type": "string", "description": "Image file path" }
                            },
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["path", "slides"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "write_xlsx",
            description: "Create or update an Excel workbook (.xlsx). Opens the file if it exists (otherwise creates it), writes values to one sheet (created if missing), and saves, keeping existing formatting. Use 'cells' for individual cells ({\"A1\": \"Name\", \"B2\": 42, \"C2\": \"=SUM(B2:B10)\"}) and/or 'rows' for a block of rows starting at start_cell. Strings starting with '=' are formulas. null clears a cell. Read the workbook first if it exists.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "sheet": { "type": "string", "description": "Sheet name (default: first sheet, or Sheet1 for new files)" },
                    "cells": { "type": "object", "description": "Map of cell address to value", "additionalProperties": {} },
                    "rows": { "type": "array", "items": { "type": "array", "items": {} }, "description": "2D array of values" },
                    "start_cell": { "type": "string", "description": "Top-left cell for rows (default A1)" },
                    "bold_first_row": { "type": "boolean", "description": "Bold the first written row (header)" },
                    "delete_sheet": { "type": "string", "description": "Name of a sheet to delete" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "edit_file",
            description: "Replace old_string with new_string in a workspace file: the way to change an existing file, including fixing compiler errors one at a time. new_string replaces only the matched text, not the whole file. Use write_file only for new files or when nearly every line changes. Read the file with read_file first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "glob_search",
            description: "Find files by glob pattern.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "grep_search",
            description: "Search file contents with a regex pattern. Skips .git, .claw, node_modules, target, dist, .build and coverage below the searched path (search inside one by naming it as the path).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" },
                    "glob": { "type": "string" },
                    "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"], "description": "content: matching lines; files_with_matches (default): file names only; count: matches per file" },
                    "-B": { "type": "integer", "minimum": 0 },
                    "-A": { "type": "integer", "minimum": 0 },
                    "-C": { "type": "integer", "minimum": 0 },
                    "context": { "type": "integer", "minimum": 0 },
                    "-n": { "type": "boolean" },
                    "-i": { "type": "boolean" },
                    "type": { "type": "string" },
                    "head_limit": { "type": "integer", "minimum": 1 },
                    "offset": { "type": "integer", "minimum": 0 },
                    "multiline": { "type": "boolean" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "WebFetch",
            description:
                "Fetch a URL, convert it into readable text, and answer a prompt about it.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "format": "uri" },
                    "prompt": { "type": "string" }
                },
                "required": ["url", "prompt"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        #[cfg(feature = "x11")]
        ToolSpec {
            name: "X11",
            description: "Control the user's Linux desktop (X11) like a person: `windows` lists windows (id, title, class, geometry); `screen` gives screen size, mouse position and the active window; `screenshot` captures the screen, a `window` or a region (x, y, width, height) and shows it to you; `focus`, `close`, `move_resize` a window; `launch` a program (`command`, optionally `wait_for` its window title); `wait_window`; `type` text and `key` presses (xdotool names: \"ctrl+s\", \"Return\", \"alt+Tab\", several separated by spaces) into the focused window, or into `window` (refused when that window is hidden or can't get focus, so input never lands elsewhere); `click` (button 1 left, 3 right; count 2 = double), `move_mouse`, `drag` (x, y to to_x, to_y), `scroll` (direction, count) at screen coordinates, or relative to `window`'s top-left corner when `window` is given; `clipboard_get`, `clipboard_set`. `window` is an id or part of a title. Take a screenshot to check what happened before acting further. Cheaper than screenshots: `ocr` returns the text of a `window`/region (or `image` file) with screen boxes; the accessibility actions work on named controls of GTK/Qt/Electron apps: `ui_apps`, `ui_find` (app, name, role e.g. \"push button\"), `ui_tree` (app or element, depth), `ui_click`, `ui_read`, `ui_set_text` (element id from ui_find, text). Prefer the `Browser` tool for web pages.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["windows", "screen", "screenshot", "focus", "type", "key", "click", "move_mouse", "drag", "scroll", "close", "move_resize", "launch", "wait_window", "clipboard_get", "clipboard_set", "ocr", "ui_apps", "ui_find", "ui_tree", "ui_click", "ui_read", "ui_set_text"] },
                    "element": { "type": "string", "description": "Element id from ui_find/ui_tree" },
                    "app": { "type": "string" },
                    "name": { "type": "string" },
                    "role": { "type": "string" },
                    "depth": { "type": "integer", "minimum": 0 },
                    "image": { "type": "string" },
                    "window": { "type": "string" },
                    "text": { "type": "string" },
                    "keys": { "type": "string" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "to_x": { "type": "integer" },
                    "to_y": { "type": "integer" },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "button": { "type": "integer", "minimum": 1, "maximum": 9 },
                    "count": { "type": "integer", "minimum": 1 },
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "command": { "type": "string" },
                    "wait_for": { "type": "string" },
                    "timeout": { "type": "integer", "minimum": 1 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "Browser",
            description: "Use a real Chrome window (claw's own profile, logins kept) by page elements, not pixels; prefer it over X11 for anything on the web. Actions: `open` (url) in the current tab; `elements` lists visible links, buttons and fields with numbers; `click` (id or selector); `type` (text into id or selector, submit to press Enter, clear default true); `key` (Enter, Tab, Escape, ArrowDown, ctrl+a); `read` page text (selector, max_chars); `scroll` (direction); `wait` (text or selector); `back`, `forward`, `reload`; `eval` (script, JavaScript, returns its value); `screenshot` (full_page) shows you the page; `tabs`, `new_tab` (url), `switch_tab`/`close_tab` (tab); `start` (headless). Numbers from `elements` change when the page changes: list again after navigating.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "tabs", "open", "new_tab", "switch_tab", "close_tab", "read", "elements", "click", "type", "key", "scroll", "back", "forward", "reload", "wait", "eval", "screenshot"] },
                    "url": { "type": "string" },
                    "id": { "type": "integer", "description": "Element number from `elements`" },
                    "selector": { "type": "string", "description": "CSS selector, instead of id" },
                    "text": { "type": "string" },
                    "keys": { "type": "string" },
                    "submit": { "type": "boolean" },
                    "clear": { "type": "boolean" },
                    "script": { "type": "string" },
                    "direction": { "type": "string", "enum": ["up", "down"] },
                    "tab": { "type": "string" },
                    "full_page": { "type": "boolean" },
                    "max_chars": { "type": "integer", "minimum": 200 },
                    "headless": { "type": "boolean" },
                    "timeout": { "type": "integer", "minimum": 1 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "COM",
            description: "Automate Windows applications through COM (Windows or WSL only): Word, Excel, PowerPoint, Outlook, Access, Visio, and anything with a ProgID (Shell.Application, WScript.Shell, WbemScripting.SWbemLocator, Schedule.Service, …). Objects live in one PowerShell session under names you choose. Actions: `create` (object, prog_id, visible default true) starts an app; `attach` (object, prog_id) connects to a running one; `get` (object, path) reads a property, e.g. path `ActiveWorkbook.Name` or `ActiveSheet.Range(\"A1:C3\").Value2` (2-D values come back as rows); `set` (object, path, value; rows like [[1,\"a\"],[2,\"b\"]] become a 2-D array for ranges); `call` (object, path of a method, args), e.g. `Documents.Open` with [\"C:\\\\x.docx\"]; `inspect` (object, path) lists members and signatures, use it to learn an API; `objects`; `release` (object, quit); `progids` (filter) lists registered ProgIDs; `run` (script) runs PowerShell in the session, objects are $global:<name>. Use collection.Item(1) for indexes. Windows paths only.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "attach", "get", "set", "call", "inspect", "objects", "release", "progids", "run"] },
                    "object": { "type": "string", "description": "Name of the object in the session, e.g. excel" },
                    "prog_id": { "type": "string" },
                    "path": { "type": "string" },
                    "value": {},
                    "args": { "type": "array" },
                    "visible": { "type": "boolean" },
                    "quit": { "type": "boolean" },
                    "script": { "type": "string" },
                    "filter": { "type": "string" },
                    "timeout": { "type": "integer", "minimum": 1, "description": "Seconds (default 120)" }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "Download",
            description: "Save a file to the user's computer: an image or document from the web (https URL), or a copy of a local file (path or file://). By default it goes into ~/Downloads under the name the server or URL gives, never overwriting (a ` (1)` suffix is added). Use it when the user asks to download or save something you showed or found. Returns the saved path.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "https URL, file:// URL or local path of the file" },
                    "save_to": { "type": "string", "description": "Directory (ending in /) or file path to save to; default ~/Downloads" },
                    "name": { "type": "string", "description": "File name to use inside save_to" }
                },
                "required": ["url"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "SocialMedia",
            description: "Save the images and videos of an Instagram, Facebook or Pinterest post, reel, video or pin, given its link (share and short links such as pin.it and fb.watch work), or of an Instagram profile's latest posts (its link, or `@username`; `count` posts, default 6). Uses each site's own web API, so there is no need to dig image addresses out of the page. Saves into ~/Downloads/claw-social/<platform> and returns the saved paths plus `show` lines (`![…](path)`) that display the images in your reply. Public posts work without login; for others a Netscape cookie file at ~/.claw/cookies/<platform>.txt is used when present.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Link to the post, reel, video or pin" },
                    "dest": { "type": "string", "description": "Directory to save into; once given, later calls in this session use it too. Default ~/Downloads/claw-social/<platform>" },
                    "count": { "type": "integer", "minimum": 1, "maximum": 24, "description": "Instagram profile: how many of its latest posts (default 6)" }
                },
                "required": ["url"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "WebSearch",
            description: "Search the web for current information and return cited results.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 2 },
                    "allowed_domains": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "blocked_domains": {
                        "type": "array",
                        "items": { "type": "string" }
                    }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "TodoWrite",
            description: "Update the structured task list for the current session.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string" },
                                "activeForm": { "type": "string" },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"]
                                }
                            },
                            "required": ["content", "activeForm", "status"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["todos"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "Skill",
            description: "Load a local skill definition and its instructions.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "skill": { "type": "string" },
                    "args": { "type": "string" }
                },
                "required": ["skill"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "Agent",
            description: "Launch a sub-agent that works on a delegated task with its own tools and context, and return its final result. Give it a complete, self-contained prompt. subagent_type: Explore (read-only search), Plan (read-only planning), Verification (can run commands), fork (a copy of you that starts with this whole conversation, so its prompt only needs the task; for side work that needs the context), the name of a custom agent listed in the system prompt, or omit for a general-purpose agent that can edit files and run commands. Set run_in_background to true to keep working while it runs: you are notified with its result when it finishes, so do not poll or sleep for it.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "description": { "type": "string", "description": "Short (3-5 word) label for the task" },
                    "prompt": { "type": "string", "description": "The full task for the sub-agent" },
                    "subagent_type": { "type": "string" },
                    "name": { "type": "string" },
                    "model": { "type": "string", "description": "Model for the sub-agent; defaults to the current session's model" },
                    "run_in_background": { "type": "boolean", "description": "Return immediately; the result arrives as a notice when the agent finishes" }
                },
                "required": ["description", "prompt"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "ToolSearch",
            description: "Search for deferred or specialized tools by exact name or keywords.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1 }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "NotebookEdit",
            description: "Replace, insert, or delete a cell in a Jupyter notebook.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "notebook_path": { "type": "string" },
                    "cell_id": { "type": "string" },
                    "new_source": { "type": "string" },
                    "cell_type": { "type": "string", "enum": ["code", "markdown"] },
                    "edit_mode": { "type": "string", "enum": ["replace", "insert", "delete"] }
                },
                "required": ["notebook_path"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "Sleep",
            description: "Wait for a specified duration without holding a shell process.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "duration_ms": { "type": "integer", "minimum": 0 }
                },
                "required": ["duration_ms"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "SendUserMessage",
            description: "Send a message to the user.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string" },
                    "attachments": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "status": {
                        "type": "string",
                        "enum": ["normal", "proactive"]
                    }
                },
                "required": ["message", "status"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "Config",
            description: "Get or set Claude Code settings.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "setting": { "type": "string" },
                    "value": {
                        "type": ["string", "boolean", "number"]
                    }
                },
                "required": ["setting"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "EnterPlanMode",
            description: "Enable a worktree-local planning mode override and remember the previous local setting for ExitPlanMode.",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "ExitPlanMode",
            description: "Restore or clear the worktree-local planning mode override created by EnterPlanMode.",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "StructuredOutput",
            description: "Return structured output in the requested format.",
            input_schema: json!({
                "type": "object",
                "additionalProperties": true
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "REPL",
            description: "Execute code in a REPL-like subprocess.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "code": { "type": "string" },
                    "language": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 1 }
                },
                "required": ["code", "language"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "PowerShell",
            description: "Execute a PowerShell command with optional timeout.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Timeout in MILLISECONDS (120000 = 2 minutes). Omit it unless the command may hang."
                    },
                    "description": { "type": "string" },
                    "run_in_background": { "type": "boolean" }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "AskUserQuestion",
            description: "Ask the user a question and wait for their answer. Use it when a decision is genuinely the user's (a choice between valid approaches, a preference, missing information) instead of guessing; don't use it for things you can find out yourself. Give 2-4 short options, put the one you recommend first and set `recommended: true` on it, and add a one-line `description` with the trade-off. The user can always type their own answer instead, so don't add an \"Other\" option. Set `multi_select: true` when several options can be chosen together (shown as checkboxes). Omit `options` to ask for free text.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "The complete question, ending with a question mark."
                    },
                    "header": {
                        "type": "string",
                        "description": "Very short topic label shown before the question, e.g. \"Database\"."
                    },
                    "options": {
                        "type": "array",
                        "items": {
                            "anyOf": [
                                { "type": "string" },
                                {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string" },
                                        "description": { "type": "string" },
                                        "recommended": { "type": "boolean" }
                                    },
                                    "required": ["label"]
                                }
                            ]
                        }
                    },
                    "multi_select": {
                        "type": "boolean",
                        "description": "Let the user choose several options (checkboxes)."
                    }
                },
                "required": ["question"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "TaskCreate",
            description: "Create a background task that runs in a separate subprocess.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "description": { "type": "string" }
                },
                "required": ["prompt"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "RunTaskPacket",
            description: "Create a background task from a structured task packet.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "objective": { "type": "string" },
                    "scope": { "type": "string" },
                    "repo": { "type": "string" },
                    "branch_policy": { "type": "string" },
                    "acceptance_tests": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "commit_policy": { "type": "string" },
                    "reporting_contract": { "type": "string" },
                    "escalation_policy": { "type": "string" }
                },
                "required": [
                    "objective",
                    "scope",
                    "repo",
                    "branch_policy",
                    "acceptance_tests",
                    "commit_policy",
                    "reporting_contract",
                    "escalation_policy"
                ],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "TaskGet",
            description: "Get the status and details of a background task by ID.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" }
                },
                "required": ["task_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "TaskList",
            description: "List everything running in the background with its status: tasks (TaskCreate), background shells and monitors (bash run_in_background, Monitor) and sub-agents (Agent run_in_background). Stop any of them with TaskStop, read output with TaskOutput, message an agent with SendMessage.",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "TaskStop",
            description: "Stop a running background task by ID.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" }
                },
                "required": ["task_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "TaskUpdate",
            description: "Send a message or update to a running background task.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "message": { "type": "string" }
                },
                "required": ["task_id", "message"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "TaskOutput",
            description: "Retrieve the output produced by a background task.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" }
                },
                "required": ["task_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "WorkerCreate",
            description: "Create a coding worker boot session with trust-gate and prompt-delivery guards.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "cwd": { "type": "string" },
                    "trusted_roots": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "auto_recover_prompt_misdelivery": { "type": "boolean" }
                },
                "required": ["cwd"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "WorkerGet",
            description: "Fetch the current worker boot state, last error, and event history.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" }
                },
                "required": ["worker_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "WorkerObserve",
            description: "Feed a terminal snapshot into worker boot detection to resolve trust gates, ready handshakes, and prompt misdelivery.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" },
                    "screen_text": { "type": "string" }
                },
                "required": ["worker_id", "screen_text"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "WorkerResolveTrust",
            description: "Resolve a detected trust prompt so worker boot can continue.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" }
                },
                "required": ["worker_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "WorkerAwaitReady",
            description: "Return the current ready-handshake verdict for a coding worker.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" }
                },
                "required": ["worker_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "WorkerSendPrompt",
            description: "Send a task prompt only after the worker reaches ready_for_prompt; can replay a recovered prompt.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" },
                    "prompt": { "type": "string" },
                    "task_receipt": {
                        "type": "object",
                        "properties": {
                            "repo": { "type": "string" },
                            "task_kind": { "type": "string" },
                            "source_surface": { "type": "string" },
                            "expected_artifacts": {
                                "type": "array",
                                "items": { "type": "string" }
                            },
                            "objective_preview": { "type": "string" }
                        },
                        "required": ["repo", "task_kind", "source_surface", "objective_preview"],
                        "additionalProperties": false
                    }
                },
                "required": ["worker_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "WorkerRestart",
            description: "Restart worker boot state after a failed or stale startup.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" }
                },
                "required": ["worker_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "WorkerTerminate",
            description: "Terminate a worker and mark the lane finished from the control plane.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" }
                },
                "required": ["worker_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "WorkerObserveCompletion",
            description: "Report session completion to the worker, classifying finish_reason into Finished or Failed (provider-degraded). Use after the opencode session completes to advance the worker to its terminal state.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "worker_id": { "type": "string" },
                    "finish_reason": { "type": "string" },
                    "tokens_output": { "type": "integer", "minimum": 0 }
                },
                "required": ["worker_id", "finish_reason", "tokens_output"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "TeamCreate",
            description: "Create a team of sub-agents for parallel task execution.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "prompt": { "type": "string" },
                                "description": { "type": "string" }
                            },
                            "required": ["prompt"]
                        }
                    }
                },
                "required": ["name", "tasks"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "TeamDelete",
            description: "Delete a team and stop all its running tasks.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "team_id": { "type": "string" }
                },
                "required": ["team_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "CronCreate",
            description: "Schedule a prompt to run in this session: recurring (default) or once, at times given by a 5-field cron expression in local time (`*/10 * * * *`, `0 9 * * 1-5`, `@hourly`). It runs as a new turn when the session is idle at that time; tasks last as long as the session.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "schedule": { "type": "string", "description": "Cron expression (also accepted as `cron`)." },
                    "cron": { "type": "string" },
                    "prompt": { "type": "string" },
                    "recurring": { "type": "boolean" },
                    "description": { "type": "string" }
                },
                "required": ["prompt"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "CronDelete",
            description: "Cancel a task scheduled with CronCreate, by its id.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "cron_id": { "type": "string" }
                },
                "required": ["cron_id"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "CronList",
            description: "List all scheduled recurring tasks.",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "LSP",
            description: "Code intelligence from a language server (rust-analyzer, pyright/pylsp, typescript-language-server, gopls, clangd, … whichever is installed; `lspServers` in settings adds others): jump to definitions and implementations, find references, hover for types and docs, list a file's or the workspace's symbols, walk call hierarchies, and get a file's errors and warnings. line and character are 1-based, as an editor shows them. The first request for a language starts its server, which may need a while to index.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "operation": { "type": "string", "enum": ["goToDefinition", "findReferences", "hover", "documentSymbol", "workspaceSymbol", "goToImplementation", "prepareCallHierarchy", "incomingCalls", "outgoingCalls", "diagnostics"] },
                    "filePath": { "type": "string" },
                    "line": { "type": "integer", "minimum": 1 },
                    "character": { "type": "integer", "minimum": 1 },
                    "query": { "type": "string", "description": "For workspaceSymbol." }
                },
                "required": ["operation", "filePath"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "ListMcpResources",
            description: "List available resources from connected MCP servers.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string" }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "ReadMcpResource",
            description: "Read a specific resource from an MCP server by URI.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string" },
                    "uri": { "type": "string" }
                },
                "required": ["uri"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "McpAuth",
            description: "Authenticate with an MCP server that requires OAuth or credentials.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string" }
                },
                "required": ["server"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "RemoteTrigger",
            description: "Trigger a remote action or webhook endpoint.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "method": { "type": "string", "enum": ["GET", "POST", "PUT", "DELETE"] },
                    "headers": { "type": "object" },
                    "body": { "type": "string" }
                },
                "required": ["url"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "MCP",
            description: "Execute a tool provided by a connected MCP server.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string" },
                    "tool": { "type": "string" },
                    "arguments": { "type": "object" }
                },
                "required": ["server", "tool"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "TestingPermission",
            description: "Test-only tool for verifying permission enforcement behavior.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string" }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::DangerFullAccess,
        },
        ToolSpec {
            name: "GitStatus",
            description: "Show the working tree status (branch, staged, unstaged, untracked). Equivalent to 'git status --short --branch'. Use this instead of running git status via bash to get structured, parseable output.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "short": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "GitDiff",
            description: "Show changes between commits, the index, and the working tree. Supports staged changes ('git diff --cached'), specific paths, commit ranges, and comparing two commits. Use this instead of running git diff via bash to get structured output.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "staged": { "type": "boolean" },
                    "commit": { "type": "string" },
                    "commit2": { "type": "string" }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "GitLog",
            description: "Show commit history. Supports limiting count, filtering by author/date/path, and oneline format. Defaults to the last 20 commits. Use this instead of running git log via bash to get structured output.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "count": { "type": "integer", "minimum": 1 },
                    "oneline": { "type": "boolean" },
                    "author": { "type": "string" },
                    "since": { "type": "string" },
                    "until": { "type": "string" }
                },
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "GitShow",
            description: "Show a commit, tag, or tree object. Use format to control output: patch (default) shows the full diff, stat shows a diffstat summary, and metadata shows commit info without the diff. Supports showing a specific file at a commit (commit:path) for patch/stat output. Use this instead of running git show via bash to get structured output.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "commit": { "type": "string" },
                    "path": { "type": "string" },
                    "stat": { "type": "boolean" },
                    "format": { "type": "string", "enum": ["patch", "stat", "metadata"] },
                },
                "required": ["commit"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "GitBlame",
            description: "Show what revision and author last modified each line of a file. Supports line range filtering (start_line, end_line). Use this instead of running git blame via bash to get structured output.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
    ]
    .into_iter()
    .chain(local_tools::specs())
    .chain(pty_tool::specs())
    .chain(code_search::specs())
    .chain(dev_tools::specs())
    .chain(hawkscan::specs())
    .chain(github::specs())
    .chain(huggingface::specs())
    .chain(code_exec_specs())
    .chain(external_agent::specs())
    .chain(apply_patch::specs())
    .chain(media::specs())
    .chain(signals::specs())
    .chain(session_search::specs())
    .collect()
}
