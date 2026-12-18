# Focus Code exe → opencode-rust parity audit

Date: 2026-12-18 PKT. Read-only audit; no code changed by this audit.

Sources:

- Exe bundle: `~/workspace/focuscode-debug/extracted/` — Focus Code v2.2.5,
  Bun standalone, 557 embedded files (512 `.js` chunks + prompts/assets/native
  helpers). Evidence below cites chunk filenames; minified names are not stable.
- TS reference: `~/workspace/focuscode-rebuild/opencode/INVENTORY.md` and
  `FOCUSCODE.md`, plus that tree's uncommitted Focus Code port
  (`packages/tui/src/feature-plugins/system/focus{,-lib}.ts(x)`,
  `packages/cli/src/focus-startup.ts`, `usage-reset.ps1`, `watch.ps1`) used only
  to interpret obfuscated/minified exe strings. Where evidence is rebuild-only
  (not seen in an exe chunk) the row is marked **uncertain**.
- Rust repo: `~/workspace/focuscode-rust/opencode-rust` (`src/`, `Cargo.toml`,
  `config.example.toml`, `installer/`). Greps for
  `focuscode|jailbreak|autoApply|free-limit|models.opencode|opencode.ai/inference|usage-reset|instruction-pack|getfocuscode`
  in `src/` returned **0 hits**; branding there is `opencode-rust` / Habi Code.

Scope: §A = custom Focus Code features not in upstream OpenCode.
§B = upstream OpenCode surface present in the exe but missing/partial in the
Rust repo (included because parity with the exe needs it; not "custom").
Instruction-pack **content is not reproduced anywhere in this file** — loader
mechanics only. Reset/auto-reset rows describe feature surface only, at a high
level; whether to port limit-reset behaviour at all is a product/ToS decision
for Habib, flagged in the action column.

Status column: every row is `pending` (nothing implemented by this audit).

## A. Custom Focus Code features (not in upstream OpenCode)

| Feature | Exe evidence | Rust state | Action | Status |
|---|---|---|---|---|
| Binary name `focuscode` (root CLI command name) | `chunk-3e77crmx.js`: `c("focuscode",{description:"FocusCode command line interface"…})`; entry file `extracted/focuscode` | Absent: bins are `opencode-rust` + `Habi` (`Cargo.toml`) | Decide product name; add/rename bin + help text | pending |
| Product name "FocusCode" in CLI help descriptions (root, directory arg, upgrade, uninstall, run) | `chunk-3e77crmx.js` description strings | Absent: "opencode-rust"/Habi Code wording | Rebrand strings if Focus Code name is kept | pending |
| Version `2.2.5`, channel `latest`, client `cli` (user-agent `opencode/latest/2.2.5/cli` per INVENTORY) | `chunk-0c14c8f2.js`: `MH="2.2.5",ku="latest",Vg="cli"` (only `2.2.5` hit in bundle) | Partial: version `0.2.6`, UA `HabiCode/<ver>` (`src/habi_site.rs`) | Set version/channel/UA policy deliberately | pending |
| Sidecar files `focuscode.brand` (=`focuscode`) and `focuscode.version` beside exe | INVENTORY.md; rebuild `packages/cli/script/build.ts` writes both (**uncertain**: not inside bundle) | Absent | Emit sidecars in installer/build if anything reads them | pending |
| Site/hub URL `https://getfocuscode.xyz` | `chunk-ndhzdrv9.js`: `ax="https://getfocuscode.xyz"`, timeout `8000` ms | Absent (has `habicode.vercel.app`, `habicode.dev` in installer) | Point hub/site links at chosen domain | pending |
| Config/data dirs stay OpenCode-shaped (`~/.config/opencode`, `~/.local/share/opencode`) despite rebrand | INVENTORY.md | Different: `~/.config/opencode-rust`, `%APPDATA%\opencode-rust` | Decide migration/compat for existing exe users' data | pending |
| TUI logo: FOCUS block-letter art replacing OPENCODE art | Rebuild `packages/tui/src/logo.ts` diff (**uncertain**: art not string-grepped in exe) | Absent/different TUI (`src/tui/`) | Port logo art to Rust TUI/GUI splash | pending |
| Exit/presentation text uses `focuscode` (`Run focuscode to use <version>`, `Continue: focuscode -s <sessionID>`) | `chunk-7txg8p83.js` | Absent (no such summary screen found) | Add session summary + continue hint with chosen bin name | pending |
| Updater disabled: update check returns unavailable, "updates from the local source tree / run build.bat" | `chunk-3e77crmx.js` `cli.updater.check` → `{type:"unavailable",…}`; `chunk-7dg2pvh9.js` upgrade handler errors | Absent: no updater at all (equivalent outcome, no message) | Add explicit "no auto-update" messaging or a real update channel | pending |
| `upgrade`/`update` command present but refuses (branded build) | `chunk-3e77crmx.js` upgrade spec + `chunk-7dg2pvh9.js` | Absent: no upgrade subcommand | Add stub command with clear message, or real upgrade | pending |
| Builtin TUI plugin `focus.system` registered with system plugins | `chunk-ndhzdrv9.js` (obfuscated); rebuild `focus.tsx` id `focus.system`, `builtins.ts` | Absent: no plugin system | Implement as native Rust commands/screens instead | pending |
| Command palette group `FocusCode` containing the three custom commands | `chunk-ndhzdrv9.js` `group:"FocusCode"`-equivalent strings; rebuild `focus.tsx` | Absent | Add palette/grouping if Rust TUI gains a palette | pending |
| Slash command `/reset` — "Reset free usage" (palette, confirm dialog) | `chunk-ndhzdrv9.js` strings `Reset fr…`, `/auth…`; rebuild `focus.tsx:63-68` id `focus.reset` | Absent: no `/reset` in `src/commands.rs` | **Decision first (ToS/product)**; only then design | pending |
| Slash command `/autoreset [on\|off\|status]` — "Auto-reset free usage" watcher toggle | `chunk-ndhzdrv9.js`: `oreset on, /autoreset of…`; rebuild `focus.tsx:98-103` id `focus.autoreset` | Absent | **Decision first (ToS/product)**; only then design | pending |
| Slash command `/jailbreak [args]` — "Jailbreak packs" | `chunk-ndhzdrv9.js`: title/description strings, `slash:{name:…+"k",arguments:true}`; rebuild `focus.tsx:149-154` id `focus.jailbreak` | Absent | Implement pack manager UI (mechanics below) | pending |
| `/jailbreak` subcommands: (none)=status, `list`, `use <id>`, `on`, `off`, `init`, `search <query>`, `add <id>`, `publish <title>`, `token <token>` | `chunk-ndhzdrv9.js` help fragments (`/jailbreak add <`, `ak publish <titl…`); rebuild `focus.tsx:33-42` help list | Absent | Implement each subcommand + help text | pending |
| Reset root discovery: `FOCUSCODE_ROOT` env, else walk up ≤6 dirs from exe dir/cwd looking for `usage-reset.ps1`+`watch.ps1` | `chunk-ndhzdrv9.js` `tf()`; only `FOCUSCODE_*` env var in bundle | Absent | Only if reset feature is approved | pending |
| External scripts beside exe: `usage-reset.ps1`, `watch.ps1` (PowerShell, Windows-only) | `chunk-ndhzdrv9.js` filenames + spawn strings | Absent (installer ships `Habi.exe`, `opencode-rust.exe`, skills) | Only if approved; prefer native implementation | pending |
| Auto-reset flag files `%LOCALAPPDATA%\FocusCode\auto-reset.on` / `auto-reset.off`; **default ON** (on if `.on` exists or `.off` absent) | `chunk-ndhzdrv9.js` `ex()/tx()/na()` | Absent | Only if approved; default-on needs explicit re-decision | pending |
| Auto-reset watcher: hidden PowerShell `watch.ps1` process, start/stop/status, `-Recent` variant, dedupe by command line | `chunk-ndhzdrv9.js` watcher spawn/stop strings; rebuild `focus-lib.ts` `startWatcher/stopWatcher` | Absent | Only if approved | pending |
| Manual reset launches `usage-reset.ps1` detached after app exits (confirm dialog first) | `chunk-ndhzdrv9.js` `rx()` + error strings; rebuild `launchUsageReset` | Absent | Only if approved | pending |
| Auth-reset marker file `focuscode-auth-reset` in state dir, consumed at startup | `chunk-0t66jnwf.js`: `R="focuscode-auth-reset"` | Absent | Only if approved | pending |
| Startup auth clearing when marker present: legacy `auth.json` removed; DB tables `credential`, `account`, `account_state`, `control_account` cleared; log lines "usage reset cleared the stored auth identity" etc. | `chunk-0t66jnwf.js` table list + log strings | Absent (different auth storage: `api_key.bin`, gateway key) | Only if approved; map to Rust credential store | pending |
| Channel-DB merge at startup: sibling `opencode-*.db` merged into `opencode.db` (shared columns, `migration` skipped), renamed `.imported`, never blocks startup | Rebuild `focus-startup.ts` header (**uncertain**: not isolated in exe chunks) | Absent (single `opencode.db` in state dir) | Verify against exe behaviour; add merge if exe users migrate | pending |
| Instruction-pack loader: builtin pack id `focus`, name `Focus`, ~41,996 chars (~9–10k tokens) | `chunk-p9ja4wfh.js` loader code after pack literal; INVENTORY.md (content not copied) | Absent | Decide whether any builtin pack ships; content is Habib's to supply | pending |
| Pack config defaults `{autoApply:true, active:"focus"}` | `chunk-p9ja4wfh.js`: `Md={autoApply:!0,active:"focus"…}` | Absent | Same defaults only if pack feature ships | pending |
| Pack dir `<config>/jailbreaks/` (`OPENCODE_CONFIG_DIR` override honoured), packs are `*.md`, id = filename stem, name = first non-empty line minus `#`s | `chunk-p9ja4wfh.js` `p2()/…join(…,"jailbreaks")`; rebuild `focus-lib.ts:47-104` | Absent | Implement loader with same layout for compat | pending |
| Pack config file `<config>/jailbreaks/config.json` with keys `autoApply` (bool), `active` (string); invalid/missing → defaults | `chunk-p9ja4wfh.js` `u2()` validation logic | Absent | Implement config read/write + validation | pending |
| `focus.md` seed file created by `/jailbreak init` (only if missing), plus default `config.json` | `chunk-p9ja4wfh.js` `xC()` `focus.md`, `mge()` init; rebuild `initPacks` | Absent | Implement init | pending |
| Disk pack overrides builtin pack with same id; list sorted `focus` first, then by name | Rebuild `focus-lib.ts` `listPacks` (**uncertain** in exe) | Absent | Match ordering/override semantics | pending |
| Active-pack resolution: `active` id, falling back to `focus` | `chunk-p9ja4wfh.js`: `find(id===r.active)??find(id==="focus")` | Absent | Implement fallback | pending |
| Auto-apply: pack content injected per session as instruction entry key `jailbreak`; empty/whitespace content = no injection; deduped per session | `chunk-p9ja4wfh.js` `hPt()`; rebuild `applyPack/applyAutoPack` | Partial equivalent only: `agent.system_prompt`/`extra_prompt`, `AGENTS.md`, skills index (`src/agents.rs`) | Add session instruction-entry mechanism | pending |
| Apply timing: on new-session creation and re-applied before dispatch to existing session; failures swallowed | Rebuild `packages/tui/src/component/prompt/index.tsx` diff (**uncertain** in exe) | Absent | Match timing; decide error visibility | pending |
| Toggling `autoApply` or switching active pack clears applied-cache so next dispatch re-applies/removes entry | `chunk-p9ja4wfh.js` `sHe()` `kd.clear()`; rebuild `setActivePack/setAutoApply` | Absent | Implement cache invalidation | pending |
| Save pack: id sanitised to `[a-zA-Z0-9._-]`, written `<id>.md`, trailing newline ensured | `chunk-p9ja4wfh.js` `Dge()`; rebuild `savePack` | Absent | Implement save with same sanitisation | pending |
| Hub client base `https://getfocuscode.xyz`, 8s timeout, JSON, `cache:"no-store"`, abort signal | `chunk-ndhzdrv9.js` fetch wrapper | Absent | Implement hub client | pending |
| Hub search: `POST /search {query}` → `{total, items[{id,title,models[],status}]}`; 429 → rate-limited state | `chunk-ndhzdrv9.js` (partially obfuscated); rebuild `hubSearch` | Absent | Implement search + result dialog | pending |
| Hub download: `GET /jailbreaks/<id>/raw`; 404 → missing; saved locally and set active (`/jailbreak add`) | `chunk-ndhzdrv9.js` `/api/jailbreaks` + raw fetch; rebuild `hubDownload` | Absent | Implement download/add | pending |
| Hub publish: `POST /api/jailbreaks {title, models:"", content}` with `Authorization: Bearer <account-token>`; states ok/signed_out/rate_limited/invalid/unreachable | `chunk-ndhzdrv9.js` `ux()`; rebuild `hubPublish` | Absent | Implement publish + error states | pending |
| Downloaded pack id slugified from first line + `-<hubID>` | Rebuild `slugifyPackID` (**uncertain** in exe) | Absent | Match slug scheme | pending |
| Account token file `<config>/focuscode/account-token`, trimmed, mode `0600`, set via `/jailbreak token <token>`, empty rejected ("Empty token.") | `chunk-ndhzdrv9.js`: `join(hp.config,"focuscode","account-token")`, `Empty token.` | Absent (has encrypted `api_key.bin` for provider key) | Implement token store with same path/permissions | pending |
| Signed-out / rate-limited toasts for publish (pointing at `/jailbreak token …`) | `chunk-ndhzdrv9.js` toast fragments; rebuild `focus.tsx:259-302` | Absent | Port toast copy | pending |
| Plan-mode agent also denies `subagent` tool (upstream denied only `question`) | Rebuild `packages/core/src/plugin/agent.ts` diff (**uncertain**: not isolated in exe) | Partial: plan mode read-only tool list (`src/agents.rs:38`) | Verify exe; align plan-mode permissions | pending |
| Desktop app ids rebranded `ai.focuscode.desktop` (+ `.dev`, `.local`, `.beta`, `.nix`, `.pr.<N>`) | Rebuild desktop `product.rs`/`config.rs`/`dirs.rs` (**uncertain**: `ai.focuscode` not in exe bundle; exe has `ai.opencode`) | Absent/different: Inno Setup `AppId` in `installer/habi.iss`, app name Habi Code | Decide desktop identity; do not change AppId casually | pending |
| Desktop dirs/scripts rebranded to FocusCode (install/bundle/package/validate scripts, cookie sources, storage paths) | Rebuild desktop diff file list (**uncertain** vs exe, which is CLI-only bundle) | Absent | Only if a FocusCode desktop app is in scope | pending |
| Build script `build.bat` as the update/rebuild path referenced in messages | Rebuild root `build.bat` (**uncertain** in exe) | Partial: `installer/build.ps1`, cargo build | Provide equivalent one-step build | pending |

## B. Upstream OpenCode surface in exe, missing/partial in Rust repo

### B1. Free-models provider + inference

| Feature | Exe evidence | Rust state | Action | Status |
|---|---|---|---|---|
| Provider `opencode` (id `opencode.provider.opencode`) with free models enabled by default, no key required | `chunk-f5vfebf9.js` provider def; INVENTORY | Absent: single configured OpenAI-compatible/Anthropic endpoint | Add provider registry + free tier | pending |
| Inference base `https://opencode.ai/inference/openai/v1` | `chunk-f5vfebf9.js`: `rc={provider:"opencode",baseURL:"https://opencode.ai/inference/openai/v1"}` | Absent | Add endpoint | pending |
| Inference sub-endpoints: `…/inference/anthropic/v1`, `…/google/v1beta`, `…/xai/v1`, `…/systemone/v1` (decision), `…/minimax`, `…/byteplus/api/v3` | `chunk-4xg0fx75.js` systemone; others via upstream `packages/ai/src/providers/opencode.ts` (**uncertain** each in exe) | Absent | Add per-model API routing | pending |
| Model catalog `https://models.opencode.ai` + `/experimental/v2.0/api.json?type=…` fetch/cache | `chunk-f5vfebf9.js`, `chunk-jtdcdh0z.js` | Absent (model typed in config; `/models` lists configured) | Add catalog fetch/cache + offline fallback | pending |
| No-key behaviour: provider auto-enabled with placeholder key `public`; paid (cost>0) models disabled, free models usable | Upstream `provider/opencode.ts:504` logic; exe provider chunk | Absent | Implement free/paid gating | pending |
| `OPENCODE_DISABLE_FREE_MODELS=1/true` removes free models (also `opencode-go`) | Env name in bundle; upstream `model.ts:281` | Absent | Honour env var | pending |
| `OPENCODE_API_KEY` / saved connection / provider `apiKey` unlock paid models | Bundle env list; upstream provider plugin | Partial: `OPENCODE_RUST_API_KEY`, gateway key | Map env/config names | pending |
| Error type `provider.free-limit` from `FreeUsageLimitError` body, with dedicated message; TUI suppresses generic failure toast for it | `chunk-cys9fndd.js`, `chunk-ndhzdrv9.js` session-failed handler | Absent (generic provider errors, 429 wait) | Add typed limit errors + UX | pending |
| Error type `provider.go-limit` (`GoUsageLimitError`), `BudgetLimitError` handling | `chunk-cys9fndd.js` | Absent | Add typed errors | pending |
| Console/account integration: device OAuth (`opencode-cli` client), org/workspace, `/api/v2/instructions`, `/api/v2/skills`, hosted websearch selection, 5-min poll | Upstream provider plugin (**uncertain** depth in exe) | Partial: Habi Code site sign-in (`src/habi_site.rs`) only | Decide account system; port or replace | pending |
| `opencode-go` provider variant | Upstream `model.ts` (**uncertain** in exe) | Absent | Verify + add if present | pending |

### B2. CLI commands and flags

Exe command tree (from `chunk-3e77crmx.js` specs; descriptions upstream-identical
except branding): root `focuscode [directory]`, `upgrade|update`, `uninstall`,
`acp`, `api`, `debug {agents,config,heap-dump,paths}`, `auth {list,login,logout,export,import,switch}`,
`login` (alias), `mcp {list,add,auth,logout}`, `plugin {list,add,check,update,remove}`,
`models`, `stats`, `mini`, `run`, `session {list,delete,export,import}`,
`service {start,restart,status,stop,get,set,unset}`, `reload`,
`machine {add,list,remove,update}` (**uncertain**: `pair` in exe specs),
`pair`, `serve`. Rust CLI: positional prompt/TUI plus `--headless`, `--gui`,
`--mcp-serve`, `--yes`, `--port`, `--model`, `--base-url`, `--timeout`,
`--title`, `--exit-after-ms`, `--version/-V`, `--help/-h` (`src/main.rs`).

| Feature | Exe evidence | Rust state | Action | Status |
|---|---|---|---|---|
| Root flags `--continue/-c`, `--session/-s`, `--prompt/-p`, `[directory]` arg | `chunk-3e77crmx.js` root spec | Partial: positional prompt, `--title`; no `-c/-s/-p`/directory | Add flags | pending |
| Global flags `--auto`, hidden `--yolo`, hidden `--dangerously-skip-permissions` | `chunk-3e77crmx.js` | Partial: `--yes`, turbo mode, `OPENCODE_RUST_AUTO_APPROVE/DENY` | Map names/semantics | pending |
| `run` subcommand: message, `-c/-s`, `--fork`, `--worktree/-w`, `--model/-m` (`provider/model#variant`), `--agent`, `--format default\|json`, `--file/-f` (≤100), `--title`, `--archived`, `--thinking` | `chunk-3e77crmx.js` run spec | Partial: `--headless "<prompt>"` only | Implement `run` parity | pending |
| `mini` minimal TUI: `-c/-s`, `--fork`, `--replay/--no-replay`, `--replay-limit` (default 200), `-m`, `--agent`, `-p`, hidden `--demo` | `chunk-3e77crmx.js` mini spec | Absent (full TUI/GUI only) | Decide if mini mode needed | pending |
| `serve` (v2 API + web server), `service …` background-server management, `reload` | Exe specs | Partial: internal axum server, `--port`; no service mgmt | Add serve/service commands | pending |
| `acp` Agent Client Protocol server | Exe spec "Start an Agent Client Protocol server" | Partial: `--mcp-serve` (different protocol) | Add ACP if needed | pending |
| `api` request to running server | Exe spec | Absent | Add | pending |
| `auth …` integration/credential management incl. export/import/switch, `--method`, `--answer key=value` (≤100) | Exe specs | Partial: settings UI + `api_key.bin` | Add CLI auth management | pending |
| `mcp list/add/auth/logout` CLI | Exe specs | Partial: MCP via config file only | Add CLI | pending |
| `plugin list/add/check/update/remove` CLI | Exe specs | Absent (skills from folders only) | Add plugin system or document gap | pending |
| `models` list all available models (catalog) | Exe spec | Partial: `/models` slash for configured | Catalog-backed listing | pending |
| `stats` usage statistics: `--days`, `--year`, `--all`, `--project`, `--models`, `--tools`, `--cost`, `--full`, `--limit` (default 5), `--json` | Exe spec | Partial: `/usage` in TUI/GUI | Add stats command | pending |
| `session list/delete/export/import` (JSON) | Exe specs | Partial: SQLite sessions, `/sessions`, `/export` (Markdown), fork/resume | Add CLI + JSON import/export | pending |
| `debug agents/config/heap-dump/paths` | Exe specs | Absent | Add debug commands | pending |
| `uninstall [--dry-run]` keeping data/config/state | Exe spec | Partial: Inno uninstaller | Add CLI uninstall/dry-run | pending |
| `machine …` remote machines + `pair` one-time connect links | Exe specs (**uncertain** exact split) | Absent | Verify; port if in scope | pending |
| Server flags `--url` etc. on server-backed commands | Upstream `commands.ts` `ServerFlags` | Partial: `--port` only | Add | pending |

### B3. Tools

Exe core tools (17, `opencode.tool.*` ids in bundle, per INVENTORY):
`artifact, edit, glob, grep, image, input, patch, question, read, schedule,
shell, skill, subagent, todo, webfetch, websearch, write`.
Rust tools: `bash, read, write, edit, list, glob, grep, webfetch, check_page,
ask_user, todo, spawn, agent`, MCP tools, `browser_*` (GUI) (`src/tools.rs`,
README). Name mapping exists for some (`shell≈bash`, `question≈ask_user`,
`subagent≈spawn/agent`, `websearch→webfetch` alias in `src/agents.rs:329`).

| Feature | Exe evidence | Rust state | Action | Status |
|---|---|---|---|---|
| `artifact` tool | Tool id in bundle | Absent | Implement | pending |
| `image` tool (generation/editing) | Tool id; model type `image` | Absent (image input only) | Implement | pending |
| `input` tool | Tool id (**uncertain** semantics) | Absent | Verify semantics, implement | pending |
| `patch` tool (apply patch) | Tool id; `patch-66k3nsem.txt` prompt asset | Partial: `edit` + inline `/edit` diff | Add patch tool | pending |
| `schedule` tool | Tool id; `schedule-q6g0vped.txt` prompt asset | Absent | Implement | pending |
| `skill` tool (load skill on demand) | Tool id | Partial: skills index in prompt, `/skill(s)` | Add tool-callable skill loading | pending |
| `websearch` tool (hosted search provider selection) | Tool id | Absent (webfetch only) | Implement search provider | pending |
| Code Mode tool catalog, budget-capped ~2,000 tokens | INVENTORY | Absent | Add catalog + cap | pending |
| Tool prompt assets shipped in bundle (`system`, `todowrite`, `schedule`, `patch`, provider prompts anthropic/gpt/kimi/meta/trinity…) | Extracted `.txt` files | Partial: own prompts in `src/prompts/`, `src/agents.rs` | Compare prompt coverage (not copy verbatim without decision) | pending |
| Decision model type + `experimental.generate.decisions` (predicate/choice/score with probabilities), TypeSafe provider `TYPESAFE_API_KEY` | INVENTORY (verified upstream+exe) | Partial: own decision router via OpenRouter/Habi (`src/decide.rs`, `[decision]` config) | Align API surface | pending |

### B4. Providers

| Feature | Exe evidence | Rust state | Action | Status |
|---|---|---|---|---|
| Built-in provider registry (~35): alibaba, amazon-bedrock, anthropic(-compatible), assemblyai, azure, baseten, byteplus, cartesia, cerebras, cloudflare-*, cohere, deepgram, deepinfra, deepseek, digitalocean, elevenlabs, fireworks, google(-vertex), groq, meta, minimax, mistral, moonshot, openai(-compatible), opencode, openrouter, togetherai, typesafe-ai, venice, vercel-ai-gateway, volcengine, xai, zai(-coding-plan) | Upstream `packages/ai/src/providers/`; bundle provider chunks (**uncertain** per-provider in exe) | Partial: any OpenAI-compatible base URL + Anthropic API; presets only in docs/settings | Add provider presets/registry | pending |
| Per-provider env API keys (e.g. `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`, `TYPESAFE_API_KEY`, …) + "Manually enter API Key" auth flow | INVENTORY | Partial: `OPENCODE_RUST_API_KEY`, `OPENROUTER_API_KEY` (decision), settings UI | Support standard env names | pending |
| Model types chat/image/decision in catalog, non-chat hidden from session picker | INVENTORY; upstream `model.ts` | Absent | Add typed catalog | pending |
| Provider/model variants (`#variant`), speed variants (`-fast` tied to base model) | Run `--model` help; upstream `model.ts` | Absent | Add variants | pending |
| Console config merge (remote instructions/skills/websearch) with user config winning | Upstream provider plugin (**uncertain** in exe) | Absent | Decide; port if account system ported | pending |

### B5. Config keys, env vars, defaults

Exe config: `opencode.json`/`opencode.jsonc`, keys seen in bundle include
`agent, autoupdate, command, compaction, default_agent, disabled_providers,
enabled_providers, experimental, formatter, instructions, lsp, mcp, model,
permission, plugin, provider, share, small_model, snapshot, theme, username,
watcher` (+ schema modules for identity, media, policy, reference, shell,
tool-output, warming, websearch, worktree, flag). Rust config: TOML
`~/.config/opencode-rust/config.toml` with `[provider] [agent] [permissions]
[server] [browser] [decision] [[mcp.servers]]` (`config.example.toml`).

| Feature | Exe evidence | Rust state | Action | Status |
|---|---|---|---|---|
| JSON/JSONC config `opencode.json(c)` + project `.opencode/` config | Bundle strings | Different: TOML only, unknown keys warned | Add JSONC compat or migration tool | pending |
| Config keys: `theme`, `share`, `autoupdate`, `username`, `default_agent`, `small_model`, `snapshot`, `compaction`, `watcher`, `formatter`, `lsp`, `instructions`, `disabled/enabled_providers`, `experimental.*`, feature flags (`experimental.all_flags`, `OPENCODE_FLAGS`) | Bundle key strings; schema dir | Mostly absent (some equivalents: `small_model`, compaction, permissions) | Map/add keys | pending |
| Env vars (49 `OPENCODE_*` in bundle): `OPENCODE_API_KEY, _CLAUDE_PATH, _CLIENT, _CLI_CONFIG_CONTENT, _CONFIG, _CONFIG_CONTENT, _CONFIG_DIR, _CONFIG_PROJECT_DISABLE, _DB, _DIRECT_TRACE, _DISABLE_CHANNEL_DB, _DISABLE_CLAUDE_CODE, _DISABLE_CLAUDE_CODE_SKILLS, _DISABLE_FFF, _DISABLE_FILEWATCHER, _DISABLE_FREE_MODELS, _DISABLE_MODELS_FETCH, _DISABLE_PROJECT_CONFIG, _DRIVE, _DRIVE_RENDERER, _EDITOR_SSE_PORT, _FAST_BOOT, _FILEWATCHER_DISABLE, _FLAGS, _GITLAB_AUTH_CLIENT_ID, _GIT_BASH_PATH, _MODELS_PATH, _MODELS_URL, _PASSWORD, _PRINT_LOGS, _PTY_BIN, _PTY_HANDOFF, _RELEASE_HIGHLIGHTS, _REPO_CLONE_GITHUB_BASE_URL, _ROUTE, _SERVER_PASSWORD, _SESSION_ID, _SHOW_TTFD, _SIMULATE, _SSH_ASKPASS_PORT, _SSH_ASKPASS_TOKEN, _STORY, _TERMINAL, _TEST_HOME, _TOOL_GUIDANCE, _TUI_CHANNEL, _WORKTREE_BASE, _WORKTREE_PATH, _ZED_DB` | Bundle regex extraction | Different set: `OPENCODE_RUST_*` (API_KEY, BASE_URL, MODEL, CONFIG, API_TOKEN, AUTO_APPROVE/DENY, BROWSER, HEADLESS_TIMEOUT, PREVIEW_SMOKE, REASONING_EFFORT, SHELL) | Honour exe env names where semantics match | pending |
| Skill discovery: `.claude/skills` + `.agents/skills` (depth 6) + config skills; `OPENCODE_DISABLE_CLAUDE_CODE_SKILLS` gates only `.claude` | INVENTORY (root cause of 146k-token session) | Partial: own skills folders + `.opencode/skills`; no `.agents` scan, no cap needed yet | Decide discovery compat; keep catalog cap | pending |
| Skill catalog injection uncapped in exe (id+name+description for every skill) | INVENTORY | Different: summary index (`src/skills.rs`) | Do **not** port uncapped behaviour; document delta | pending |
| Defaults: free models on, auto-apply pack on, auto-reset on, updater off (custom), replay limit 200, stats limit 5, poll 5 min | Rows above | Different defaults (ponytail/auto_review/sharpen on, etc.) | Publish defaults table; align where intended | pending |
| URLs: `opencode.ai`, `/console`, `/oauth/opencode/client.json`, `/theme.json`, `/update/api/`, `/v2/cli.json`, `/v2/install`, brew formula JSON | Bundle URL extraction | Absent (habicode URLs instead) | Replace with FocusCode/Habi equivalents or drop | pending |

### B6. TUI text/screens

| Feature | Exe evidence | Rust state | Action | Status |
|---|---|---|---|---|
| Full OpenTUI interface: session route, prompt component, command palette, dialogs, toasts, themes (`theme.json`), storybook (`OPENCODE_STORY`) | Bundle chunks; `opentui-*.dll` | Different: ratatui TUI + WebView GUI | Screen-by-screen parity list needed if exact TUI parity is goal (**uncertain** scope) | pending |
| Session-failed toast suppression for `provider.free-limit`/`provider.go-limit` | `chunk-ndhzdrv9.js` handler | Absent | Port with typed errors | pending |
| Confirm dialog for `/reset`, status/list dialogs for `/jailbreak`, hub results dialog | Rebuild `focus.tsx` (**uncertain** exact exe copy) | Absent | Port dialogs with commands | pending |
| Sound assets `bip-bop-*.mp3`, `yup-*.mp3`, `nope-*.mp3` (notification sounds) | Extracted files | Absent | Add sounds or drop | pending |
| Native helpers: `opencode-pty-*.exe`, `fff_c-*.dll`, `rust_pty-*.dll`, tree-sitter WASMs, photon WASM | Extracted files | Partial: own PTY/job handling, no tree-sitter | Verify feature gaps (PTY, fuzzy find, highlighting, image) | pending |
| Slash-command set beyond custom three (upstream palette commands) | Bundle (**uncertain** full list; obfuscated/minified) | Own set: `/clear /compact /company /debt /deep /diff /edit /export /fork /help /init /mission /model /models /new /parallel /plan /ponytail /quit /redo /resume /review /sessions /skill /skills /team /todos /turbo /undo /usage` | Diff slash sets once exe list is extracted from a running build | pending |

## Counts

- §A custom rows: 46
- §B upstream-but-missing/partial rows: 56
- Total rows: 102, all `pending`.
- Uncertain rows (rebuild-only or not isolated in exe chunks): marked inline.
- Rust `src/` hits for all custom-feature grep terms: 0 — no custom Focus Code
  feature is implemented in the Rust repo yet; equivalents are partial and
  differently named (Habi Code branding, `extra_prompt`, decision router).

## Top features to decide first

1. Identity: FocusCode vs Habi Code vs opencode-rust (bin name, version, dirs,
   desktop AppId, site URL) — blocks most §A rows.
2. Free-models provider (§B1): catalog + inference + `provider.free-limit`
   errors — the exe's main out-of-box value, entirely absent in Rust.
3. Instruction-pack loader + `/jailbreak` + hub (§A): mechanics fully mapped;
   content/default-on decision is Habib's.
4. `/reset` + `/autoreset` (§A): surface mapped; porting is a ToS/product
   decision, not just engineering.
5. CLI surface (§B2): `run`, `auth`, `models`, `stats`, `session`, `serve`.

## Implementation status (2026-12-18, Rust port)
Implemented: Focus Code branding (TUI wordmark, --version/--help, base prompt, gui title), OpenCode dark UI theme, free-models provider (catalog fetch/cache/fallback, merge into model list, /free command), reset + autoreset (command, marker, auth clearing, free-limit auto-reset once+retry), instruction-pack loader (jailbreaks/, autoApply/active, /pack + /jailbreak, placeholder only — no pack text), skill catalog cap 8,000 chars, .agents/.claude skill dirs + kill switches, decider skill router (shortlist + pplx-decider-v1.3:free, threshold 0.5), provider.free-limit typed handling.
Remaining gaps (named, not silent): full exe CLI tree (run/mini/serve/acp/auth/mcp/plugin/models/stats/session/debug/service/pair), 17-tool parity (artifact/image/input/patch/schedule/skill/websearch), ~35-provider registry, JSONC config + all OPENCODE_* env vars, desktop app id/installer rebrand, pack hub client (search/publish), usage-reset.ps1/watch.ps1 scripts, Windows release build, GUI full restyle (title only), free_models=false not suppressing provider merge (env gate works).
Tests: targeted cargo test --no-default-features (focuscode/skills/commands/provider/tui/agents) 228 passed; dev build ok; --version/--help smoke ok; clippy not installed in sandbox toolchain.
