# CLAUDE.md — opencode-rust (product name: Habi Code)

Read this first. It is the codebase compressed into one file: the map, the
settings, the rules that no tool enforces, what the tool and this machine can
do, and what went right and wrong so far. Keep it current: when you learn
something a future session would otherwise re-learn the hard way, add it here.

Habi itself also reads this file: when a project has no `AGENTS.md`, its agent
takes instructions from `CLAUDE.md` (also `GEMINI.md`, copilot instructions,
`.cursorrules`, `.cursor/rules`). So everything here also steers Habi when it
works on its own code.

---

## 1. The codebase

### What it is

A coding agent in Rust: crate and binary `opencode-rust` (version 0.2.4,
`rust-version` 1.89, edition 2021), sold as **Habi Code**. One core, five ways in:

| Mode | How | Code |
|---|---|---|
| Terminal UI (default) | `opencode-rust` | `src/tui/`, `src/bin_cli/tui_run.rs` |
| Headless, one prompt | `--headless [--yes] [--timeout N] <prompt>` | `src/bin_cli/headless.rs` |
| Desktop app | `--gui` (wry + WebView2; the page is `src/gui.html`) | `src/gui.rs`, `src/gui/` |
| Local HTTP API + SSE, Brain view at `/brain` | started by every mode, token-guarded, loopback only | `src/server/http.rs` |
| MCP server for other agents | `--mcp-serve` (tools: run_task, ask, repo_map) | `src/mcp_serve.rs` |

Also: `opencode-rust preview <url> [--title] [--exit-after-ms]` (standalone
preview window, `src/preview.rs`); flags `--port`, `--model`, `--base-url`,
`--version`, `--help`. Cargo features: `gui` (default; `--no-default-features`
builds without GTK/WebKit) and `tester` (the friends' test build).

**The product around the code:**
- `Habi.exe` (`src/launcher.rs`) is what the Start-menu shortcut opens: the
  desktop app with no console window. `opencode-rust.exe` is the program itself.
- Installer: `installer/habi.iss` (Inno Setup 6) built by `installer/build.ps1`
  (`-SkipBuild`, `-Tester`) into `dist/HabiCode-Setup-<version>.exe` (0.1.0 to
  0.2.6 so far). Installs per user into `%LOCALAPPDATA%\Programs\Habi`, adds
  WebView2 when missing, offers Git for Windows, keeps chats and settings on
  uninstall.
- Website `habicode.vercel.app` (`src/habi_site.rs`): sign-in with the
  customer's private key, model list, ads. `gui/account.rs` is the login page.
- **Habi Code gateway**: the provider at `https://p01--caddy--pjd5xh74ttqd.code.run`
  (`config::HABI_GATEWAYS`, more with `$HABI_GATEWAY`). On it, the decision
  service is Habi's own ("bivia", `decision.habi_url`) when there is no OpenRouter key.
- **The customer build is locked** (`habi_site::provider_locked`): it drops the
  user's own system prompt, extra prompt and temperature, because the gateway
  supplies them per model. Only a build run with **`HABI_UNLOCK_PROVIDER`** set
  (your own dev build) uses them. The tester build (`src/tester.rs`) is always
  locked to a built-in address, key and model.
- Model backend experiments: `kaggle_setup_cell.py` runs Ollama on Kaggle with 2 GPUs
  (Qwen3.8-27B IQ4_XS, `OLLAMA_CONTEXT_LENGTH` 8192) behind a token-checked tunnel.

**Two git repos (careful).** `opencode-rust/` is its own repo; commit here. The
outer folder `F:\reverse enginnering` is a different repo that holds the early
history (M1 to M8.1, 14–20 Oct 2026) and an old copy of 39 opencode-rust
files, which is why its `git status` shows them as modified. Never commit
opencode-rust work in the outer repo.

### Architecture

- **One core, many clients.** `server::AppState` (shared as `Shared = Arc<AppState>`)
  owns config, the SQLite `Db`, the provider client, permissions and a broadcast
  event bus of `ServerEvent`s. Every frontend is a client of that bus: it sends
  actions in and draws the events that come out. The GUI makes no decisions in
  JavaScript; every decision is in Rust (`gui/dispatch.rs`, `gui/state.rs`).
- **Busy slots.** Every kind of run claims the chat's slot (`kick_task` /
  `claim_run` in `server/run.rs`), so Stop, a new prompt and every client can
  abort it. A run ends with exactly one `RunFinished`.
- **Projects.** Each folder is a project; a chat belongs to one and runs its
  tools, snapshots, AGENTS.md and skills there (`db.rs`, `project_folder.rs`).
  Temp, install, home and system folders are not listed as projects.

### The life of one message (follow this to understand everything)

1. `server/run.rs` `run_agent`: git snapshot for `/undo` (`gitsnap.rs`), pins from
   the text (`pins.rs`).
2. **Decide** (`decide.rs`): a cheap decision model sorts the message (build /
   fix / run / question / chat) and picks the output kind and a skill. The
   desktop app already asked while the user typed (**ghost run**, `ghost.rs`).
   A kind counts only when the model is ≥ 60% sure (`decide::KIND_MIN`). It
   also judges the size (small / medium / large).
   **Company:** a company runs from the composer's **Company** toggle (it sends
   `/company <text>`) or a typed `/company`. The CEO first asks the owner up to 4
   questions with Skip (`company/intake.rs`; "One agent / Company" when it calls
   the task small); the run ends there and the owner's next message resumes the
   company with the answers. **Off by default since 2026-11-24**
   (`agent.auto_company` = false): when turned on, `company::auto` still starts
   one for build work the model calls large at ≥ 90% (`decide::SIZE_MIN`), in words
   that ask for work, in a top-level chat in build mode. Everything else goes on
   below as one agent.
3. **What the worker is told before it starts:**
   - With `agent.sharpen` **off (the default since 2026-11-16)**: no spec. The
     worker gets the request, plus `skill_hint`'s note ("if it asks for work, read
     skill X first and follow its method") when the decision says it is a task,
     picked a skill, and the words don't ask a question (`spec::wants_an_answer`).
   - With `sharpen` on: a spec with done-when checks (`spec.rs`,
     `server/verify.rs` `make_spec`), only when the word rule
     (`spec::needs_spec`) and the decision model both say build or fix work.
   - A question gets the grounded-answer rule (`grounded.rs`: cite `file:line`).
4. **Prompt** (`agents::compose_system`, `server/prompt.rs`): base + AGENTS.md +
   skills index + project map (`repomap.rs`) + lessons + `TOOL_GUIDE`; history
   repaired and compacted to fit (`compact.rs`).
5. **Loop** (`server/agent_loop.rs` `run_loop`): stream the reply (`provider.rs`,
   `provider/anthropic.rs`), run tool calls (`server/tool_exec.rs` →
   `permissions.rs` → `tools/*`), loop guard, nudges, rewinds, tool calls written
   as text parsed back into calls. After each tool, `finish_tool_call`: stats,
   the `FileWritten` event, the post-edit check (`editcheck.rs`), the reuse gate.
6. **After the run** (`checks_after_run` in `server/run.rs`): the verify command
   and page checks (`pagecheck.rs`, keep-best rounds in `keepbest.rs`), the final
   check against the spec (only with a spec, and only if files changed), the
   design review, the automatic "ponytail" review, the "usually changed together"
   note (`cochange.rs`), then a turbo continuation if turbo is on.

### Every source file

**Entry and wiring:** `main.rs` (flags, modes, crash.log) · `lib.rs` (module list) ·
`bin_cli.rs` + `bin_cli/headless.rs`, `bin_cli/tui_run.rs` (binary-only runners) ·
`frontend.rs` (steps the TUI, headless and GUI share: `kick_team`, `kick_company`,
`switch_turbo`, missions, snapshots) · `commands.rs` (the slash-command registry,
help text and parsing) · `launcher.rs`

**Run and loop:** `server.rs` (AppState, ServerEvent, build_state) ·
`server/run.rs` · `server/agent_loop.rs` · `server/tool_exec.rs` ·
`server/prompt.rs` · `server/verify.rs` (reuse gate, `/review`, spec, final and
design checks, lessons, verify command) · `server/session_view.rs` ·
`server/http.rs` · `server/skill_install.rs` · `server/mission_run.rs` ·
`server/deep.rs` · `server/tests.rs`

**Deciding and planning:** `decide.rs` · `ghost.rs` · `spec.rs` · `pins.rs` ·
`grounded.rs` · `gaps.rs` · `starters.rs` · `mission.rs` (mission kinds and briefs)

**Orchestration:** `subagent.rs` (`spawn` and `agent` tools; at most
`agent.max_subagents` = 8 at once, the rest wait; subagents cannot spawn;
`run_role` / `ask_again` let Rust pipelines drive agents) · `team.rs` (`/team`:
planner → ≤ 4 workers → reviewer → summary) · `company/` (`/company`: owner
questions → CEO → directors → workers → evidence-first review → rework ≤ 2 → QA,
which can send work back once → one honest headline; design in
`docs/company-mode.md`): `mod.rs` (the run: `run_company_as`, rework and QA
rounds, `take_headline`), `intake.rs` (the owner's questions and the resume;
only the app's own `company-intake-` call counts, model calls are scrubbed),
`staffing.rs` (CEO prompt, `decide`, `auto`), `orders.rs` (work orders, `Job`,
`waves`, `collect`), `review.rs` (per-order diffs against a copy taken before the
work, the verify check once, QA verdict and routing, the `bench_*` seam),
`report.rs` (`headline`, summary), `text.rs`, `tests.rs` ·
`worktree.rs` (isolated workers)

**Model access:** `provider.rs` (OpenAI-compatible SSE, retries, fallback models
and providers, context-window learning, rate-limit waits shared by every agent) ·
`provider/anthropic.rs` · `conncheck.rs` (Settings → Save test) · `netwatch.rs`
(a dropped connection stops a reply within seconds) · `usage.rs` (token dashboard)

**Tools** (`tools.rs` = specs and dispatch): `tools/files.rs` (read, write, list,
atomic write) · `tools/edit.rs` (exact, then loose match) · `tools/search.rs`
(glob, grep) · `tools/shell.rs` (bash runs in Git Bash on Windows) ·
`tools/jobs.rs` (background commands) · `tools/web.rs` (webfetch and search) ·
`tools/paths.rs` (`confine_path`) · `tools/process.rs`, `tools/winjob.rs` (kill
whole process trees)

**Safety:** `permissions.rs` (allow/ask/deny, patterns, chained-command split,
code-running arguments) · `tools/paths.rs` · `editcheck.rs` + `editcheck/brackets.rs` ·
`pins.rs` · `hash.rs` (FNV-1a, fixed across builds: MCP tool names and snapshot
folders depend on it)

**Context and knowledge:** `agents.rs` (modes, roles, `compose_system`,
`TOOL_GUIDE`) · `skills.rs` (skills, slash templates, AGENTS.md, baked skills) ·
`repomap.rs` · `compact.rs` · `cochange.rs` · `src/prompts/ponytail.md`,
`src/prompts/ponytail-review.md`

**Storage:** `db.rs` (sessions, messages, projects, approvals, usage; versioned
migrations) · `todo.rs` · `sessions.rs` (`/resume`, `/diff` references) ·
`gitsnap.rs` (undo and redo) · `keepbest.rs` · `config.rs` · `settings.rs`
(GUI-saved settings; API key encrypted with Windows DPAPI in `api_key.bin`) ·
`attachments.rs` (files and screenshots, copied to `.opencode/attachments/`) ·
`changes.rs` (the Changes view's diffs)

**Inline edit:** `inline_edit.rs` (`/edit`: one completion, diff preview, accept;
plus the Tab next-edit jump list)

**Terminal UI:** `tui/mod.rs` · `tui/state.rs` (App, `on_event`) ·
`tui/state/keys.rs` · `tui/draw.rs` · `tui/tests.rs`

**Desktop app:** `gui.rs` · `gui/app.rs` (event loop) · `gui/state.rs`
(`GuiState`, tested without a window) · `gui/events.rs` (server events into the
right chat) · `gui/dispatch.rs` (one handler per page message) · `gui/ipc.rs`
(page message parser) · `gui/payload.rs` (JSON for `window.render`, only what
changed) · `gui/chats.rs` (sidebar) · `gui/settings.rs` · `gui/slash.rs` (commands
the app runs itself) · `gui/panel.rs` + `gui/nav.rs` (preview panel and its URL
rules) · `gui/bridge.rs` (agent's browser tools to the preview) ·
`gui/terminal.rs` (terminal panel) · `gui/window.rs` · `gui/native.rs` (dialogs,
notifications, one-window lock) · `gui/project.rs` · `gui/account.rs` ·
`gui/office.rs` (the Office view: an agent's department, floor and desk label) ·
`src/gui.html` (the whole page, ~7,800 lines) · `src/brain.html` (live Brain view)
· `browser.rs` (agent drives the preview) · `preview.rs` · `pagecheck.rs`
(headless Edge or Chrome)

**Integrations:** `mcp.rs` (stdio client; more than 12 tools are offered as
`mcp_search` + `mcp_call`) · `mcp_http.rs` (Streamable HTTP) · `mcp_serve.rs` ·
`habi_site.rs` · `tester.rs` · `project_folder.rs`

### Events (`ServerEvent` in `src/server.rs`)

| Event | Meaning |
|---|---|
| `AssistantDelta`, `ReasoningDelta` | Reply and thinking text as it streams |
| `ReplyRetracted` | A broken-off reply is being asked again; drop its streamed tail |
| `ToolStarted`, `ToolFinished` | One tool call |
| `ApprovalNeeded`, `ApprovalResolved` | Ask the user; how the ask ended |
| `Question` | `ask_user` with answer buttons |
| `AgentStatus` | Every subagent: id, parent, name, state, detail. It also starts and ends the agent's own chat's run state in the window: agents never get a `RunFinished` |
| `RunFinished` | Exactly one per run |
| `Note` | A line from the app (checks, reviews, hints) |
| `EditPreview`, `EditApplied` | Inline `/edit`. **`EditApplied` ends the TUI's busy state** |
| `FileWritten` | The agent's own write or edit mid-run. Must not end busy |
| `DevServer` | A dev-server URL seen in bash output |
| `Usage`, `Stats` | Tokens; laziness-meter numbers |
| `ModelInfo`, `Heartbeat` | Model list and context; endpoint probe |
| `SessionCreated`, `SessionLoaded`, `SessionList` | Chats created, switched, listed |
| `Trace` | One internal step, for the Brain view |

### Slash commands (`src/commands.rs`; the desktop app runs some itself in `gui/slash.rs`)

`/build` `/plan` (read-only) · `/turbo [prompt]` (no approvals, keeps going) ·
`/team <goal>` · `/company <goal>` · `/mission [kind] <goal> | status | stop | resume`
· `/deep [n] <task>` · `/parallel <task>` (= `/deep 2`) · `/edit <file> <what>` ·
`/review` · `/compact` · `/undo` `/redo` · `/new` `/fork` `/resume <id|n>`
`/sessions` `/diff [id|n]` `/export [path]` · `/clear` · `/model [id]` ·
`/permissions [revoke <n> | clear]` · `/init` (starter AGENTS.md) · `/skills`
`/skill install <path|url>` · `/ponytail [lite|full|ultra|off]` · `/debt`
(laziness meter) · `/gaps` · `/usage` · `/todos` · `/stop` · `/help` · `/quit`

### Settings (`config.toml`; every field is also in `config.example.toml`)

Strongest first: env `OPENCODE_RUST_API_KEY` / `_BASE_URL` / `_MODEL`, then the
config file, then defaults. `OPENCODE_RUST_CONFIG` points at another file.

- **`[provider]`** `base_url`, `api_key` (bound to the origin it was saved for;
  the app keeps that origin in `api_key_origin` and notes a withheld key in
  `key_withheld_for`),
  `model`, `api` ("openai" or "anthropic"), `max_tokens` (8192), `small_model`
  (hidden tasks), `fallback_models`, `[[provider.fallback]]` (other providers;
  the main key is never sent there), `request_timeout_secs` (600),
  `first_byte_timeout_secs` (90), `max_retries` (3), `rate_limit_wait_secs` (300),
  `reasoning_effort`, `temperature`, `images` ("auto"), `prompt_cache` ("auto"),
  `stream_usage` (true).
- **`[agent]`** `max_steps` 40 · `system_prompt` / `extra_prompt` (dropped in
  locked builds) · `ponytail` true · `auto_review` true · `auto_company`
  **false** since 2026-11-24 (true: a large build task runs as a company by
  itself; 0.2.5 shipped it on) · `sharpen` **false** ·
  `final_check` true · `design_review` true · `isolate_workers` false ·
  `max_subagents` 8 · `deep_attempts` 3 (max 5) · `repo_map_tokens` 1000 ·
  `mission_max_steps` 50 · `verify_command` none · `auto_verify` true ·
  `check_pages` true · `verify_max_rounds` 2 · `verify_timeout_secs` 600 ·
  `reuse_gate` true · `edit_check` true · `context_tokens` 0 (off; learned at
  startup) · `spec_timeout_secs` 90.
- **`[decision]`** `enabled` · `model` · `fallback_models` · `base_url` · `api_key`
  (else `$OPENROUTER_API_KEY`) · `timeout_ms` 6000 · `while_typing` true (ghost
  run) · `typing_pause_ms` 700 · `habi_url`.
- **`[permissions]`** `defaults` (per tool), `rules` (`tool`, `pattern`, `action`;
  first match wins), `approval_timeout_secs` 300.
- **`[[mcp.servers]]`** `name`, `command`, `args`, or `url` + `headers` for HTTP.
- **`[browser]`** `enabled`, `home_url`, `allow_remote`, `profile_dir` (reserved).
- **`[server]`** `port` (loopback only; 0 = any).

### Where things live

- Config: `~/.config/opencode-rust/config.toml` (here
  `C:\Users\OBSESSION\.config\opencode-rust\config.toml`; it sets the Habi gateway
  as provider, model `deepseek-v4-flash-long`, temperature 0.2, and a decision key).
- State: `%APPDATA%\opencode-rust` on Windows (XDG data dir elsewhere):
  `opencode.db`, `core.log`, `cache.log` (both rotate at 2 MB), `crash.log`,
  `api_key.bin`, lessons, snapshots.
- In a project: `.opencode/` (skills, scratch, attachments, agents), role files in
  `.claude/agents/` or `.opencode/agents/`, `AGENTS.md`.
- Bundled skills: `skills/` (37, baked into the app, incl. superpowers-licensed
  ones; see `skills/THIRD_PARTY_NOTICES.txt`). This repo's own skills:
  `.opencode/skills/code-research`, `.opencode/skills/mirofish` (MiroFish runs as an
  AGPL sidecar from `vendor/MiroFish`, git-ignored: never commit it).
  `third_party/ponytail/LICENSE` covers the vendored ponytail rules.
- Plans and history: `FIX_PLAN.md` (the 92-task plan, 30k lines),
  `PLAN_PROGRESS.md` (every task with date and test count, plus "Beyond the plan"),
  `docs/BACKLOG.md` (T-001…T-152, all done, with a "touch the same files, don't run
  in parallel" table), `GOALS.md` (browser goals A/B/C; Goal C, D2 and D3 not
  started; its status table is out of date, see Open problems),
  `M2-REPORT.md`…`M6-REPORT.md`, `docs/company-mode.md`,
  `docs/strata-design.md` (repo-memory idea), `docs/IDEAS.md` (reflexes, steering
  mid-thought), `docs/mcp-servers.md` (Context7, ast-grep, Serena), `llms.txt`.
- Benchmarks: `bench/run.py` with tasks `bench/inventory/` and `bench/homepage/`
  (a prompt and a scorer each); `bench/decide_messages.json` (67 labelled messages, 6 with `"size": "large"`)
  with `examples/decide_check.rs`; `examples/check_page.rs`; `examples/mock_llm.rs`.
  Company mode (mock model, offline, deterministic):
  `examples/review_bench.rs` + `bench/company_review/cases.json` (FROZEN: evidence,
  false alarms, QA routing, headline; four tie tests in `company/tests.rs` bind it
  to the real run, rule "extend, never weaken") and `examples/dispatch_bench.rs`
  (FROZEN: stop, ratelimit, fence, bigplan, speed; keep rules in its header).
  Not merged yet, on their own branches: `feat/company-gate-ruler`
  (`bench/company_gate.json`, 60 labelled company-or-not rows),
  `feat/company-orders` (`examples/orders_check.rs`, 40 + 17 messy-order rows),
  `feat/company-bench` (`examples/company_bench.rs`, half done).
- CI: `.github/workflows/ci.yml` (Linux and Windows build and test, no-default-
  features test, `cargo fmt --check`, clippy `-D warnings` on both, RustSec audit,
  GUI page tests).

---

## 2. Conventions no tool enforces

### Writing (code comments, docs, commits, UI text)

- Plain, short sentences. Say what happens and why, with the evidence that made
  you do it ("seen live: 307 s waiting", "measured on 55 messages"). No hype.
- Tag work with its plan ID: `B-` bug, `S-` security, `F-` feature, `P-`
  ponytail, `H-` hygiene, `T-` backlog task, `M<n>` milestone, Goal A/B/C. A changed
  spot gets a comment like `// New (B-24): …`.
- A comment gives a rule's reason and the failure it prevents, so nobody
  "simplifies" it back.
- Refactors say so: "(no logic change)" / "(moved verbatim)".
- Tasks are written with an acceptance line: "done when: …". A finished task is
  recorded in `PLAN_PROGRESS.md` with its date and the `cargo test` count.
- UI text: sentence case; contrast at least 4.5:1 for text and 3:1 for hints,
  checked in every theme (midnight sky, pure black, day sky, pixel night).

### Commits and branches

- Never commit on `main` directly. Branch (`feat/…`, `fix/…`, `split/…`,
  `backlog/…`), often in a worktree next to the repo, then merge with a merge
  commit: `Merge branch '<name>': <summary>`.
- Commit subjects: `<ID>: <sentence>` for plan tasks; otherwise one long line,
  `Add opencode-rust <thing>: <what changed and why> (<N> tests)` or `Fix
  opencode-rust …`. End with the `Co-Authored-By` trailer.
- **The working folder usually holds uncommitted work from the user and from other
  sessions running at the same time.** Never sweep it into your commit. To commit
  only your part: pick your hunks into a patch, apply it in a fresh worktree, build
  and test there, commit, then merge. If `git merge` refuses because of local edits,
  create the merge commit with `git commit-tree`, move the ref with `git update-ref`
  (old value given), and refresh only the index with `git reset -q`. The working
  files stay untouched.
- Before editing a shared file, check that another session isn't in the middle of
  changing it (`git status`, file times, running `cargo`/`rustc`).

### Code

- **Every behaviour change gets a test that reproduces the failure.** Model
  behaviour is tested against an in-test axum mock of `/v1/chat/completions` that
  answers by system prompt and last message (see `company/tests.rs`,
  `server/tests.rs`). Tests must not depend on machine speed (T-144), and tests
  that log write to a temp dir, never the real `core.log` (T-145).
- **Process in code, judgment in the model.** The main model is often weak (Qwen
  27B on Kaggle with an 8192-token context, DeepSeek on the gateway). Multi-step
  protocols are Rust pipelines (`team.rs`, `company/`) that ask the model one
  question at a time and clip what one agent hands another.
- **Every request pays for the fixed prompt.** `prompt_budget_tests` caps the
  system prompt at 1150 tokens and the tool list at 1300. Say a rule once (in
  `TOOL_GUIDE`), not in every tool description. Raising a cap needs a comment
  with the reason.
- The `edit` tool description must keep "copy old_str from the file; it must
  match once unless replace_all" and the `edits` shape; without them edits fail.
- Untrusted text (downloaded skills, MCP output, web pages, page text from the
  preview) is fenced and labelled as data, never followed as instructions.
- Blocking work (SQLite, file walks, git, diffs) runs off the async threads
  (`Db::run`, `spawn_blocking`). Aborts are signalled (`server::signal_abort`),
  never polled.
- The plan gate needs both rules: word rule and decision model. One question
  detector, `spec::wants_an_answer`, guards both the spec and the skill note; a
  `?` in pasted code or a link doesn't count. The final check runs only when the
  run changed files. The user's own main prompt turns off
  Habi's extra steps (spec, final check, design review, ponytail review).
- Formatting: `rustfmt.toml` sets `max_width = 120`. The crate was fully formatted
  on 2026-11-01 (T-140), but later commits broke that, so never run `cargo fmt`
  over everything inside a feature; format only files you own:
  `rustfmt --edition 2021 --config-path rustfmt.toml <file>`.
- Repo files are LF; git warns about CRLF on Windows. Build patches with plain
  `git diff` (with `core.autocrlf=false` every line shows as changed).

### Working with the user

- They write informal English and Roman Urdu, often without question marks and
  sometimes in capitals. Read intent, not punctuation. They want plain answers,
  real measurements, and one clear question at the end.
- Names they use: "Habi Code" (the app), "Jev / jab" (the decision model).
- Measure before claiming. Never report a feature as working without a test or
  a run that shows it; say what was not checked.

---

## 3. Capabilities

### What Habi Code can do

- **Tools for the model:** `bash` (with background jobs), `read` (with outline),
  `write`, `edit` (multi-edit, loose match), `list`, `glob`, `grep`, `webfetch` (and
  search; reads a page's markdown copy and `llms.txt`), `check_page` (real browser
  at 375 and 1440 px), `ask_user` (buttons), `todo`, `spawn` and `agent`
  (subagents), MCP tools (stdio and HTTP), and in the desktop app ten browser tools
  on the preview panel: `browser_navigate`, `browser_snapshot`, `browser_click`,
  `browser_type`, `browser_press`, `browser_scroll`, `browser_wait`,
  `browser_screenshot`, `browser_console`, `browser_eval`.
- **Modes:** build, plan, turbo, mission (typed `/mission`; the composer button
  is now Company), deep, team, company (the Company toggle or `/company`; it asks
  the owner first; `agent.auto_company` can also start it by itself), inline
  edit, review; Explore missions run read-only.
- **Providers:** any OpenAI-compatible API and native Anthropic; retries; waits
  out rate limits for every agent together; fallback models and providers; prompt
  caching with `/usage` showing cache hits; learns the model's context window at
  startup; compacts at about 80% and recovers when a chat outgrows the window;
  repairs cut-off tool arguments; reads tool calls written as text (Qwen,
  wrapper-less, flat-argument forms) and maps other agents' tool names to ours;
  delivers the prompt to servers that drop the system role.
- **Desktop app:** projects with chats grouped by folder, pinned and archived;
  preview panel with the agent driving it; terminal panel (Ctrl+`); Settings
  (Ctrl+,) with provider presets, model list, encrypted key, prompt and
  temperature, appearance, token usage; Changes view with line comments for the
  agent; attachments (pick, paste or drop; images reach vision models); `/` and
  `@` autocomplete; next-step chips after a run; git branch chip; notifications;
  zoom; drafts per chat; message queue; rewind; ghost-run guess under the box;
  agents panel with an Office view (every agent as a character); Brain view.
- **Safety:** permission rules per tool and pattern with "always allow" scoped to
  the workspace; workspace confinement; checked web fetches (public addresses
  only); keys kept out of child processes and logs; token and loopback Host check
  on the local API; constraint pins; post-edit checks; git snapshots for undo;
  whole process trees killed on stop (Job Objects on Windows).

### What this machine can and cannot do (Windows 10, old laptop)

- `cargo test --lib` takes **about 11 minutes** after any change. Batch edits,
  run it in the background, and save the output under `target/`.
- **Edge headless does not work here**: `--dump-dom` prints nothing and
  `--screenshot` almost never writes a file. So 4 browser tests fail for
  environment reasons, not code (`pagecheck::tests::{a_real_browser_catches_layout_bugs,
  an_app_with_its_own_api_is_checked_through_its_server,
  screenshots_are_taken_at_desktop_and_phone_width}`,
  `server::tests::the_design_review_shows_the_model_its_page`), and
  `tests/gui/run.sh` says "page produced no results". Test the GUI page instead by
  serving it (the `gui-tests` config in `F:\reverse enginnering\.claude\launch.json`,
  port 8767) and opening `/panel.html` in the built-in browser at 1280×800.
- The GPU (Intel HD 3000) cannot run egui, glow or wgpu; that is why the desktop
  app is a WebView2 page. Keep GUI drawing to HTML, SVG and light CSS.
- Measured for the WebView2 choice (M4): shell process ~18 MB, WebView2 ~230–270 MB
  across 6 processes, window up in 0.6–1.2 s warm, ~5–6 s on the very first start.
- Available: Git Bash and PowerShell, Python (run scripts with `python -I`; set
  `sys.stdout.reconfigure(encoding="utf-8")` before printing non-ASCII), ffmpeg
  and ffprobe, the OpenRouter decision key in the user config, the built-in browser.
- Bash-tool heredocs mangle `\\n`, `\\u00b7` and non-ASCII. For patches with
  those, write a Python script with the Write tool and run it.
- **Never share one `CARGO_TARGET_DIR` between git worktrees.** Every worktree
  builds the same package name and version, so cargo can treat another branch's
  `libopencode_rust` as fresh and test that code instead of yours (seen
  2026-11-22: "no bench_baseline in company" in a worktree whose mod.rs exported
  it). Each worktree builds in its own `target/`; verify main in a separate clean
  dir (`target-verify/`).
- **Disk:** each worktree's own `target/` is 3–7 GB and F: has ~90 GB; it filled to
  0 bytes on 2026-11-23 ("LLVM ERROR: IO failure ... no space on device"). Delete a
  worktree's `target/debug` once its branch is merged, and keep at most 3 live
  build dirs. The main checkout's `target/` (~35 GB) holds old debug output from
  the shared-target days and possibly release builds for the installer.
- **Load:** at most 2 cargo builds at once, `-j 2` each. More than that made the
  laptop shut down once (2026-11-22). A full `cargo test --lib` under that load
  takes 20–40 min, and timing asserts can fail (see Open problems).

### Commands

```
cargo test --lib > target/test.log 2>&1        # ~11 min; read the log after
cargo test --lib -- <name>                     # one test (still compiles first)
cargo build --example decide_check
./target/debug/examples/decide_check.exe bench/decide_messages.json --show
cargo run --example mock_llm -- 18080          # mock provider for end-to-end runs
python -I bench/run.py --tasks homepage        # a whole benchmark task
powershell -ExecutionPolicy Bypass -File installer\build.ps1   # the installer
```

---

## 4. Log of successes and failures

Newest first. Each entry: what happened, the cause, and what to do now.

### 2026-11-24 … 29 — 0.2.6 released, live tests, duplicate work fixed

- **Release 0.2.6** (installer SHA-256 e6e281ed…8b9b, 8,926,962 bytes, live on
  habicode.vercel.app since 2026-11-29, deployment dpl_6pSdKsq4GmF5EyaGU9m1wjbuq85v;
  the parent session re-downloaded it and the hash matched; 0.2.5's URL now 404s).
  Built from main e2b266f. The website session deployed it after Toheed's own "Yes,
  publish 0.2.6" there (that project's rule: every publish needs his OK in its chat).
  Release text: the automatic company start is OFF by default now.
- **Success — first live company runs** (release build, headless `/company`, the Habi
  gateway, a one-page bakery site): run 1 (before the fix) finished in 673 s with QA
  PASS and a good page, but cost ~620k tokens, because Engineering AND Design each
  ordered the whole site (same two files) and the orders only took turns.
- **Fix — B-dedup** (`orders::fold_covered`, merged e2b266f): an order whose files
  another order covers is folded into it with both directors' instructions; directors
  are told who else plans. 5 tests; `cargo test --lib` 860/861 (the known flake).
- Runs after the fix: in both the CEO staffed only product, engineering and QA (one
  order), so `fold_covered` was not exercised live. Run 2 was cut by an internet drop
  (the headline honestly said "QA gave no verdict · 0 approved, 1 open"). Run 3: built
  and approved in 205 s for ~190k tokens, but QA got **401 "Key is blocked"** from the
  gateway mid-run, so QA gave no verdict. The configured key needs unblocking on the
  gateway (an account matter, not code).
- Not done yet: a live run where Design is staffed (to see a fold), the questions-first
  step in the real window (headless skips it), and a QA verdict on a live run after the
  fix.


- **Success — what is in main (880e678), all against mock models:**
  - Office view as an HTML org chart on the theme colours, a state word on every
    card (F-office-ui; checker 14 → 19/19).
  - `company.rs` split into `company/` (no logic change).
  - The composer's Mission toggle became a **Company** toggle (typed `/mission`
    still works).
  - **The CEO asks the owner first** (F-ceo-5, the user's request): up to 4
    questions with Skip, "One agent / Company" for a small task; the answer is
    saved first, an intake expires after 30 min, only the app's own intake call
    counts. `agent.auto_company` now defaults to **false** (0.2.5 users lose the
    automatic company unless they set it: put it in the release notes).
  - CEO safety (B-ceo-1): Stop checked first and kept a Stop; under auto an
    unreadable or failed CEO call is one agent; Product and QA always staffed.
  - Evidence-first review (T-R1): a director sees each order's real diff (also for
    new files, non-git folders, bash writes, files over 32 KB via line hashes) and
    the verify check once; `review_bench` evidence_caught 0/11 → 11/11.
  - QA closes the loop (T-R2): FAIL findings go back to the owning orders once, QA
    looks again, one honest headline for both ends; qa_route_score 26.3 → 100,
    headline_right 0/19 → 19/19.
  - Stop really stops (B-stop-race): `dispatch_bench` stop_left_busy 20 → 0,
    requests_after_stop 30 → 0. Whole replies kept (B-report-cap, `Ended.text`)
    and parsed for orders and verdicts: a 6-order plan lost 6 orders, now 0.
  - Last full run: `cargo test --lib` 856/856; page tests 316/316.
- **How it was done:** a parent session ran directors (plans), researchers (test
  rows), coders (one worktree each, an autoresearch keep-or-revert loop where a
  metric existed) and one QA agent; board in `F:\reverse enginnering\.claude\team\`
  (`parent.md` holds every decision). Rulers were frozen only after QA read them.
- **Lessons (do these now):**
  - QA caught rulers that could be gamed (a review bench a file dump would max,
    a deadlock test that could not deadlock, "never start a company" scoring
    best, "limit 1 forever" winning on rate limits). Read a ruler adversarially
    before freezing it; tie a bench's seam to what the real run sends.
  - A security fix needed two rounds: adversarial verifiers found a second save
    path that skipped the scrub (`save_cut_off_calls`). Scrub at one point that
    every path passes, then check every writer.
  - Shared `CARGO_TARGET_DIR` across worktrees ran the wrong branch's code;
    `isolation: worktree` cuts from the session's current repo (one coder landed
    in the outer repo); worktree agents can't write outside their worktree.
- **Not done (postponed, in priority order):** a live run with a real model (never
  done); F-rate-gate (the 429 gate rework; plan in the team board); F-write-fence;
  B-ord-3/B-ord-4 parser hardening and file ownership (`feat/company-orders` has the
  ruler; hold-out baseline 15/19 kept off the repo); dir-budget's budget and notes
  per department; T-ceo-3b/T-ceo-4 live tuning; the `company_bench` fixes.

### 2026-11-22 — 0.2.5 released: no ads and no model picker in 0.2.4

- **Failure, fixed — 0.2.4 showed no model picker and no ad.** Reported by the user.
  Causes: (1) core.log 2026-11-21 18:46: `models: asking the website for models: …
  dns error` (same for ads) at start, and `gui/account.rs` `start_ads` only tried
  again after ADS_EVERY (10 min), so the whole 2-minute session had a disabled picker
  and no ads; (2) the only live ad was slot "right", which `gui.html` hides when the
  preview is open or the spread container is under 1040 px (a 1366-px laptop with the
  sidebar), and the banner showed only "middle" ads, so no ad showed anywhere.
  Fix B-ads-retry: retry after 5/15/30/60 s on failure (`next_fetch_wait`, 1 test).
  Fix B-ads-fallback: the banner shows the square's ad when the square can't be seen
  (class `ad-from-square`; checked with jsdom on the real ad code, 9/9).
  Lesson: read core.log first; the website side (`/api/app?models=1`, `?ads=1`) was fine.
- **Release 0.2.5** (installer SHA-256 138aa2d1…be6238, live on habicode.vercel.app,
  built from the working folder with company mode, automatic start ON): `cargo test
  --lib` 808/809, the one failure the known flake `ended_jobs_are_pruned` (3/3 alone).
  Two sessions shared this folder; the build waited for the other session's go-ahead.
- Customers without their own OpenRouter key get decisions from the website's
  `/api/decisions` (Bivia). It forwards at most 4 choice questions (`MAX_QUESTIONS`):
  kind, output, size and skill fit, but a 5th question would be dropped. Non-"kind"
  questions time out after ~3.8 s, so "size" can be missing and the run stays one agent.

### 2026-11-22 — company mode without the command

- **Success — the company starts by itself for a big project.** Users don't type
  slash commands, so `/company` went unused. The decision model now also judges
  size (small / medium / large); `company::auto` runs a message as a company when
  it is build work, judged large at ≥ 90%, in words that ask for work, in a
  top-level chat. Questions ("who are you", "what can you do", "how would you
  build a store?"), chat and smaller work stay one agent; the CEO's staffing
  step is the last check; `agent.auto_company = false` turns it off. Measured on
  67 messages: all 6 whole-app projects scored 99% large; the two smaller
  requests the model also called large scored 68% and 87%, so the line is 90%;
  every question stayed one agent (one big-project question scored 95% large and
  the word check stopped it). 3 new tests.

### 2026-11-22 — first live company run, found by the user

- **Failure, fixed — an agent's chat stuck on "Thinking…".** The user opened a
  worker's chat from a finished `/company` run: it stayed busy, Stop printed
  "Stopping…" six times and stopped nothing (core.log: `stop: no run found`), and a
  typed message stayed queued. Cause: an agent's chat is marked running by its
  output or approvals, but subagents end with an `AgentStatus`, never a
  `RunFinished`, so the window never cleared it. Fix (`gui/events.rs` `on_agent`):
  the agent's status starts and ends its chat's run state; Stop on an agent's chat
  stops the agent (`subagent::stop`); Stop where nothing runs ends the window's
  run state like a stopped run; one "Stopping…" line however often it is pressed.
  Lesson: core.log said the truth (`run finished`, then `no run found`); read it first.
- **Failure, fixed — Code panel showed line numbers and no code.** `#code-pre` was a
  flex child stretched to the panel's height with its own `overflow-x: auto`, so
  it scrolled apart from the numbers; scrolled to the end, only numbers showed.
  Numbers were 11.5 px, code 12.5 px, so they drifted apart. Also every repaint
  forced the panel open, back to Code and to the bottom, and a background chat's
  file could take the panel. Fixed in `gui.html` (one scroll box, one font size,
  show a file once when it changes) and `gui/events.rs` (only the chat on screen).
  These fixes sit on the user's own uncommitted Code-panel work.
- Live run facts: model `google/gemma-4-31b-it` on the Habi gateway, turbo mode;
  the CEO staffed product, engineering and QA; two engineering workers.

### 2026-11-21

- **Success, in two rounds — questions turning into work.** The cheap model
  reads some questions as fixes. Round 1 fixed the spec path: the final check runs
  only when files changed (`server/run.rs`), the spec is worded as a guess
  (`spec::for_model`), the word rule spots a `?` anywhere and openers like
  "explain" / "tell me" / "one question", and a kind counts only at ≥ 60%
  (`decide::KIND_MIN`). Measured on 55 messages: plan-or-not right 55/55; the 22
  real tasks scored 70–99%.
  **Mistake in round 1:** it was checked on the spec path only, but `sharpen` is
  off by default (and in the user's config), so the live path was `skill_hint`.
  Round 2: the question check became `spec::wants_an_answer`, shared by the spec
  and `skill_hint`; the skill note is worded as a guess; a `?` in pasted code
  (`read(p)?;`) or a link (`?id=3`) no longer counts. Lesson: before calling a
  fix done, check which path the user's own settings actually run.
- **Success — company mode Phase 1** (`/company`, `src/company.rs`, 8 tests, 798
  library tests pass). Tested against a mock model only; never run live.
- **Success — Phase 2, the Office view**: Agents box → "Office view" draws the
  chat's agents as characters in a cut-open office (CEO, directors' offices,
  workers' desks, state bubbles, places / tokens / time), and a click opens an
  agent's chat. Built from the existing payload plus `gui/office.rs`; 11 new page
  tests in `tests/gui/panel.js` (285 of 285 pass, run in the built-in browser with
  `localStorage` cleared: leftover sidebar state from an earlier run fails 3
  sidebar tests). Checked with fake data only, not with a live company run.
- **Failure — a background test run was lost** when the session ended mid-build;
  its log showed only "Compiling". Don't trust a log without a `test result` line.

### 2026-11-19 / 20

- **Failure, fixed — "write straight to the file" broke the TUI.** The new event
  reused `EditApplied`, whose TUI handler sets `busy = false`: after the agent's
  first write the header said "ready", Esc stopped working, and `/team` could run
  beside the agent. Fixed with a separate `FileWritten` event. Lesson: check every
  consumer of an event before reusing it.
- **Failure, fixed — the same change dropped the `edit` tool's rules** and pushed
  the system prompt to 1167 tokens (cap 1100). Fixed by restoring the rules and
  saying the new rule once in `TOOL_GUIDE` (cap raised to 1150, with a reason).
- **Failure — a full test run didn't compile** because another session was
  mid-edit in `src/editcheck.rs`. Lesson: two sessions share this folder.
- **Failure — logs went to a path that didn't exist** (another session's
  scratchpad). Keep test logs under `target/`.
- **Success — a scoped commit and merge without touching the user's
  work-in-progress** (hunk-picked patch, tested in a worktree, merged with
  `commit-tree`). Removing that worktree failed with "Permission denied" while the
  session was still inside it; git dropped it and an empty folder stayed.
- **Flaky:** `tools::review_fix_tests::ended_jobs_are_pruned` fails in full runs
  under load (23 > 22 jobs: once on 2026-11-19, twice on 2026-11-21) and passes
  every time alone (8 of 8). Not caused by any change since; it needs its own fix.

### 2026-11-14 … 16 — decision model and reliability

- **Success:** an OpenRouter decision model before every message. On 48 messages
  the plan gate made no mistake once it needed both the word rule and the model.
  Defaults: `perplexity/pplx-decider-flash-v1.3:free`, then
  `~perplexity/pplx-decider-flash-latest`, then `~typesafe/jev-latest`.
- **Failure → design:** a main-model spec call took 74–300 s live, so the spec now
  comes from the decision's output kind with no main-model call.
- **Failure → design:** one decide call took 23 s live, so the ghost run asks while
  the user types and reuses the answer.
- **Failure → default changed (2026-11-16):** the spec's guess of what the user
  wanted overrode what they asked for, so `sharpen` is now off by default.
- **Not adopted:** Laya (local 421M decision model); no better than the word rule.
- Also shipped: constraint pins, grounded answers, "usually changed together",
  `/gaps`, empty-chat starters, the connection check on Settings save,
  `--mcp-serve`, the Brain view, a give-up on providers that send no headers after
  `first_byte_timeout_secs` (asked once more), `[[provider.fallback]]`, the
  installer, the customer and tester builds.

### 2026-11-01 … 04

- **Success:** `server.rs`, `tools.rs`, `gui.rs` and `main.rs` split by concern;
  long functions broken into named helpers with no logic change; the 152-task
  backlog (`docs/BACKLOG.md`) closed, mostly blocking calls moved off the async
  threads, aborts signalled, logs rotated, accessibility in the GUI; clippy clean
  with `-D warnings`; crate formatted and checked in CI (T-140).
- **Failure, fixed (11-02):** a dropped internet connection left a reply waiting a
  minute; `netwatch.rs` now stops it within seconds. `/compact` left the GUI busy;
  a stopped run reported success; Esc and `/stop` didn't stop a TUI run.
- **Ideas picked (11-04):** reflexes and steering mid-thought (`docs/IDEAS.md`),
  not built.

### 2026-10-22 … 31 — the fix plan and what followed

- **Success:** all 92 FIX_PLAN tasks done in two days (tests went from 185 to 397,
  and to 459 with the work right after), each recorded in `PLAN_PROGRESS.md`. Plus: prompt caching, projects, agent roles
  from files, the agents panel, page checks in a real browser with keep-best
  rounds, Settings with an encrypted key, attachments, the Changes view, desktop
  commands, deep mode, the terminal panel, the project map, mission mode (modelled
  on Freebuff), themes, the token dashboard, the spec and final check, your own
  system prompt in Settings.
- **Failure → fix (10-23):** the first benchmark against Freebuff
  (`bench/inventory`): Freebuff 100/100, opencode-rust 72/100. The code passed all
  12 checks, but the run ended on an OpenRouter 429 after 25 tool calls (~106k
  tokens) spent fighting the shell: `bash` ran `cmd /C` and Rust's quoting broke
  every quoted command. Now `bash` runs Git Bash when installed
  (`OPENCODE_RUST_SHELL=cmd` keeps cmd), and rate limits are waited out.
- **Measured (10-24):** on the user's real 1.9M-token chat, 83% of input came from
  the prompt cache against a best possible ~97%; fixed what we caused (wasted turbo
  rounds, lessons changing per request) and log every request.
- **Failure, fixed (10-24):** "API Offline" with a working server: a Cloudflare
  quick tunnel resolved to two addresses and one never answered; the status check
  had no connect timeout.
- **Failure, fixed (10-24):** a reply that only announced work ("I'll replace
  index.html…") ended the run; now it gets a nudge. Zero-width characters hid such
  replies from the check.
- **Failure, fixed (10-24 … 26):** the user's Qwen model wrote tool calls into the
  reply text, in several shapes; they are now parsed and run, and the tool guide
  spells one form out.
- **Failure, fixed (10-31):** undo overwrote work done outside the app after a run;
  streamed replies were cut by the request timeout; the API key could be sent to a
  different host.

### 2026-10-14 … 20 — the start (in the outer repo)

- M1 terminal agent → M2 agent layer (modes, skills, commands, compact, fork and
  diff, git undo, subagents, MCP) → M3 inline `/edit`, Tab jump, team reviewer →
  M4 embedded preview (wry + WebView2 chosen over Blitz, which runs no JavaScript,
  and Servo) → M5/M6 missions, todos, ponytail, discoverability → M7 agents panel →
  M8 desktop shell → M8.1 visual pass.
- **Failure → design:** egui could not run on the Intel HD 3000, so the desktop app
  became a WebView2 page.

### Open problems (check before starting related work)

- The CI job `cargo fmt --check` fails on this tree: on 2026-11-21 it listed
  unformatted code in 32 files. Format them in one separate commit.
- Company mode has run live once (2026-11-22: a snake game, `gemma-4-31b-it` on
  the Habi gateway, turbo), BEFORE the 2026-11-22 … 24 work. Nothing since (the
  owner's questions, evidence review, QA loop, new Office view) has been run with
  a real model. No benchmark of plain agent vs `/team` vs `/company` yet
  (`docs/company-mode.md` section 8).
- Small follow-ups found by the 2026-11-24 adversarial checks: `intake::start`
  should re-check abort / `is_superseded` right before `store()` (a sub-ms race
  between two `/company` sends); a stopped `run_saved` says "company failed:
  stopped" instead of `RUN_STOPPED`; `/team` in plan mode bails before saving
  "/team goal", so an older intake stays open; the ghost preview still makes a
  decision call while the owner types an intake answer.
- `browser::lease_tests::one_agent_at_a_time_holds_the_panel` asserts < 300 ms
  and failed once under build load (passes alone): a second flake next to
  `ended_jobs_are_pruned`, against T-144.
- `src/server/mission_run.rs:68` `parse_verdict` is unused (a build warning), and
  clippy `-D warnings` fails on 8 older spots (mission_run.rs:68,
  editcheck/brackets.rs:188, pins.rs:90, provider.rs:2198-2228, tool_exec.rs:116).
- The 4 Edge-headless tests can't pass on this machine (section 3).
- `GOALS.md`'s status table is from 2026-10-21 and out of date: since then the
  screenshot tool (F-04), an MCP server (Goal C1, `--mcp-serve`) and an installer
  were built. Still not started: browser profiles, tabs, downloads, reader mode
  and history (the rest of Goal C).
