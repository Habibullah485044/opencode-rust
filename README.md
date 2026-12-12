# opencode-rust

A lightweight AI coding agent written in Rust. It talks to any
**OpenAI-compatible** chat endpoint (OpenRouter, OpenAI, Groq, Ollama, Gemini's
OpenAI endpoint, or a local mock) and works inside your project folder. It can
read, search and edit files and run commands. It asks before risky actions
unless you allow them.

Three ways to use it:

| Mode | Command |
|---|---|
| Terminal UI (default) | `opencode-rust` |
| One prompt, no UI | `opencode-rust --headless "fix the failing test"` |
| Desktop app with a browser panel (Windows, WebView2) | `opencode-rust --gui` |
| MCP server for other agents (stdin/stdout) | `opencode-rust --mcp-serve` |

## Features

- Tools for the model: `bash`, `read`, `write`, `edit`, `list`, `glob`, `grep`,
  `webfetch`, `check_page`, `ask_user`, `todo`, `spawn` and `agent` (subagents),
  tools from MCP servers (stdio or Streamable HTTP), and `browser_*` tools in the
  desktop app.
- Permissions: allow / ask / deny per tool, pattern rules, approval prompts,
  "always allow".
- Plan mode (read-only) and build mode. Turbo mode (no prompts — use with care).
- Subagents (`explore`, `worker`), `/team` (planner → workers → reviewer → summary),
  `/mission` briefings.
- Sessions stored in SQLite: fork, resume, diff, export to Markdown, `/compact`.
- Git-snapshot `/undo` and `/redo` of the agent's changes.
- Inline `/edit` with a diff preview.
- Skills and slash-command templates from Markdown files; `AGENTS.md` project
  instructions.
- "Ponytail" lazy-senior-dev discipline and an automatic review after changes
  (see Credits).
- Ghost run (desktop app): while you type, the decision model guesses what the
  message is and which files it names; the guess shows under the box (click the
  kind to correct it) and is reused when you send, so work starts at once.
- Pins: "don't touch the gui", "only edit db.rs", "no new dependencies" in a
  message are checked in code before every write of that task.
- `/gaps`: the tasks no skill covered, most asked first: the next skill to write.
- Settings → Save fixes common address mistakes and tests the connection; the
  status pill names the cause (out of credit, rate-limited, wrong address…).
- `provider.fallback_models`: another model of the same provider when the main
  one keeps failing.
- `webfetch` asks for markdown and reads a page's markdown copy when it offers
  one (`Link: rel=alternate; type=text/markdown`), and points at `/llms.txt`.
- After a change, git history names files that usually change with it but were
  left alone; `/deep` compares its attempts in one table.
- `--mcp-serve`: an MCP server for other agents (run_task, ask, repo_map). See
  `llms.txt`.

## Build

You need Rust (stable) and git.

- **Windows:** `cargo build --release` → `target\release\opencode-rust.exe`.
  The desktop app needs the Microsoft Edge WebView2 Runtime (preinstalled on
  Windows 11 and most Windows 10).
- **Linux:** the default build includes the desktop window and needs GTK/WebKit:
  `sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev` (Ubuntu 24.04).
  Without them, build the terminal UI and headless mode only:
  `cargo build --release --no-default-features`.
- **macOS:** not tested.

## Configure

Copy `config.example.toml` to `~/.config/opencode-rust/config.toml`
(Windows: `C:\Users\<you>\.config\opencode-rust\config.toml`), or point the
environment variable `OPENCODE_RUST_CONFIG` at any file. The smallest config:

```toml
[provider]
base_url = "https://openrouter.ai/api/v1"
api_key = "your-key"
model = "openai/gpt-4o"
```

Environment variables override the file: `OPENCODE_RUST_API_KEY`,
`OPENCODE_RUST_BASE_URL`, `OPENCODE_RUST_MODEL`.

When `XDG_CONFIG_HOME` is set, the default config file is
`$XDG_CONFIG_HOME/opencode-rust/config.toml` instead.

State lives in `%APPDATA%\opencode-rust` (Windows) or
`$XDG_DATA_HOME/opencode-rust`, by default `~/.local/share/opencode-rust`
(Linux/macOS):

| File | What it holds |
|---|---|
| `opencode.db` | Sessions, messages, token usage and todo lists (SQLite) |
| `core.log` | Internal errors and warnings of the core |
| `cache.log` | One line per provider request: the cached share of the prompt |
| `crash.log` | Fatal errors and panics |
| `api-token` | The local API's bearer token (unless `$OPENCODE_RUST_API_TOKEN` is set) |
| `api_key.bin` | The API key saved in the desktop app's Settings (encrypted) |
| `snaps_*/` | Git snapshots for `/undo` and `/redo`, one folder per workspace |
| `workers/` | Git worktrees of isolated workers while they run |
| `worker-patches/` | Isolated workers' changes, saved as patch files |

## Use

Run `opencode-rust --help` for all options. Common ones:

| Option | Meaning |
|---|---|
| `--headless "prompt"` | Run one prompt, print the result, exit |
| `--yes` | Headless only: approve tool calls without asking (default: deny) |
| `--gui` | Desktop app instead of the terminal UI |
| `--model NAME` / `--base-url URL` | Override the provider for this run |
| `--port N` | Port of the local API (default: random, loopback only) |
| `--timeout N` | Headless only: give up after N seconds with exit code 124 (default 7200, 0 = none; also `OPENCODE_RUST_HEADLESS_TIMEOUT`) |
| `preview <url> [--title T] [--exit-after-ms N]` | Open a standalone preview window (title default `preview`; `--exit-after-ms` closes it after N ms) |

A missing or malformed option value (`--port abc`, `--model` at the end)
stops with exit code 2 and says which option is wrong.

### Environment variables

| Variable | Meaning |
|---|---|
| `OPENCODE_RUST_CONFIG` | Path of the config file to use (it must exist) |
| `OPENCODE_RUST_API_KEY` | Provider API key (overrides the file; never saved) |
| `OPENCODE_RUST_BASE_URL` | Provider base URL (overrides the file) |
| `OPENCODE_RUST_MODEL` | Model id (overrides the file) |
| `OPENCODE_RUST_API_TOKEN` | Bearer token of the local HTTP API (else a random one per start) |
| `OPENCODE_RUST_AUTO_APPROVE` | `1`: headless runs approve tool calls, like `--yes` |
| `OPENCODE_RUST_AUTO_DENY` | `1`: headless runs deny every approval; wins over `--yes` |
| `OPENCODE_RUST_HEADLESS_TIMEOUT` | Headless time limit in seconds when `--timeout` is not given (default 7200, 0 = none) |
| `OPENCODE_RUST_SHELL` | Windows: `cmd` runs `bash` tool commands in `cmd.exe`; a path to a `bash.exe` picks that Git Bash (default: Git Bash when found) |
| `OPENCODE_RUST_BROWSER` | Path of the Edge or Chrome that `check_page` and screenshots use |
| `XDG_CONFIG_HOME` | Default config file becomes `$XDG_CONFIG_HOME/opencode-rust/config.toml` |
| `XDG_DATA_HOME` | Linux/macOS: state folder becomes `$XDG_DATA_HOME/opencode-rust` |

The local HTTP API needs a bearer token (`Authorization: Bearer <token>`); the
token comes from `$OPENCODE_RUST_API_TOKEN` or from a fresh random file printed
at start. Only `/api/health` is open, and only to requests addressed to
`127.0.0.1`.

Inside the terminal UI, type `/` for the command palette or press F1:

| Command | What it does |
|---|---|
| `/build`, `/plan` | Normal mode / read-only plan mode |
| `/clear`, `/new` | Clear the view (history kept) / start a fresh session |
| `/compact` | Summarize old history, keep the recent tail |
| `/debt` | Laziness Meter: lines added/deleted, reuse hints |
| `/diff [id\|n]`, `/fork`, `/resume <id\|n>`, `/sessions` | Work with sessions |
| `/edit <file> <what>` | Inline edit with a diff preview |
| `/export [path]` | Write the transcript to Markdown |
| `/help` | Command and key reference |
| `/init` | Create a starter `AGENTS.md` |
| `/mission [kind] <goal>` | Mission mode: a coordinator splits the goal into steps; each step runs as its own worker run, is checked (tests, page check) and gets a receipt; then the coordinator goes on, redoes the step (3 tries), adds a step or finishes. Works without you (approvals are automatic while it runs, deny rules still apply) until the goal is reached or `agent.mission_max_steps` (50; 0 = no limit). An Explore mission is one read-only run. The Mission button in the desktop app does this for one message |
| `/mission status` / `stop` / `resume` | The plan with each step's state and receipt; stop; carry on after a stop, pause or restart |
| `/model [id]` | Show or switch the model |
| `/deep [n] <task>` | Deep mode: try the task n times (default 3, at most 5), each in its own git worktree; every attempt is checked (tests/build, page check) and the best one is applied (`/undo` takes it back). The Deep button in the desktop app does the same for one message |
| `/parallel <task>` | Same as `/deep 2 <task>` |
| `/ponytail [lite\|full\|ultra\|off]` | Show or set the ponytail rules' level for this chat |
| `/review` | Senior-dev review of the uncommitted changes |
| `/skill install <path\|url>`, `/skills` | Install / list skills |
| `/team <goal>` | Plan → parallel workers → review → summary |
| `/todos` | Show this session's todo list |
| `/turbo [prompt]` | Full access, no approvals (careful) |
| `/undo`, `/redo` | Restore / re-apply the last git snapshot |
| `/usage` | Token usage and prompt-cache savings |
| `/quit` | Exit |

## Permissions and safety

By default the reading tools are allowed: `read`, `list`, `glob`, `grep`,
`webfetch`, `check_page`, `mcp_search`, plus `ask_user`, `todo`, `spawn` and
`agent` (a subagent still asks before its own writes and commands), and the
browser tools that only look (`browser_navigate`, `browser_snapshot`,
`browser_wait`, `browser_screenshot`, `browser_scroll`, `browser_console`).
`bash`, `write`, `edit` and the browser tools that act (`browser_click`,
`browser_type`, `browser_press`, `browser_eval`) ask first; unknown tools,
MCP tools included, ask. Change this in `[permissions.defaults]` (a tool you
leave out keeps its default) and add rules:

```toml
[[permissions.rules]]
tool = "bash"
pattern = "cargo test*"
action = "allow"
```

File rules are matched against the path relative to the workspace (`src/main.rs`);
paths outside the workspace look like `outside:/abs/path`.

In headless mode nobody can answer a prompt — tool calls are denied unless you
pass `--yes` (or set `OPENCODE_RUST_AUTO_APPROVE=1`); `OPENCODE_RUST_AUTO_DENY=1`
always forces deny. Turbo mode skips prompts entirely; only `deny` rules still
apply.

"Always allow" answers belong to the workspace you made them in, not to every
project you ever open.

## Extending

- **Project instructions:** put an `AGENTS.md` in your project root (`/init` makes one).
- **Skills:** `.opencode/skills/<name>.md` or `.opencode/skills/<name>/SKILL.md`,
  with optional frontmatter (`name`, `description`). User-wide:
  `~/.config/opencode-rust/skills/`.
- **Command templates:** `.opencode/commands/<name>.md`; `$ARGUMENTS` is replaced
  by what you type after `/<name>`.
- **Subagent roles:** Markdown files with `name`, `description` and optional
  `tools`, `model`, `max_steps`, `isolation` frontmatter; the body is the role's
  system prompt. They are read from `~/.config/opencode-rust/agents/*.md`
  (yours; may replace a built-in role, and without `tools:` gets every tool),
  and from the project's `.claude/agents/` and `.opencode/agents/`. A project
  role without a `tools:` line is read-only (`read`, `list`, `glob`, `grep`,
  `webfetch`; `tools: all` asks for every tool), and one named like a built-in
  or user role loads as `project-<name>` instead of replacing it.
- **MCP servers:** a program over stdio (`command`, `args`), or a Streamable
  HTTP server (`url`, optional `headers`; nothing is started):

```toml
[[mcp.servers]]
name = "my-server"
command = "npx"
args = ["-y", "some-mcp-server"]

[[mcp.servers]]
name = "remote"
url = "https://example.com/mcp"
[mcp.servers.headers]
Authorization = "Bearer your-token"
```

## Development

```
cargo build
cargo test
```

End-to-end runs without a real model: start the mock with
`cargo run --example mock_llm -- 18080`, then run opencode-rust with
`OPENCODE_RUST_BASE_URL=http://127.0.0.1:18080/v1` and `OPENCODE_RUST_MODEL=mock`.

Desktop page tests: `bash tests/gui/run.sh` (needs Microsoft Edge).

Plans and history: `GOALS.md`, `M2-REPORT.md` … `M6-REPORT.md`, `FIX_PLAN.md`.

## Credits and licenses

- opencode-rust is MIT-licensed — see `LICENSE`.
- The ponytail prompts (`src/prompts/ponytail*.md`, built into the system
  prompt) come from https://github.com/DietrichGebert/ponytail, MIT, © DietrichGebert —
  see `NOTICE` and `third_party/ponytail/LICENSE`.
- MiroFish (optional sidecar, AGPL-3.0) is **not** included; run it as a separate program.
