# Company mode: a CEO, directors and workers

Design proposal, 2026-11-20. Status: design only. Nothing here is built or measured yet.

---

## 1. What we want

One big task is run like a company runs a project:

- **You** are the owner. You give the goal and judge the result.
- **The main agent is the CEO.** It decides which departments work on the task and settles conflicts between them.
- **Directors** each own one area (engineering, design, QA, …). They turn the goal into work orders and check the work that comes back.
- **Workers** do one work order each.

Two rules from the request are fixed:

1. Every agent reports strictly to the main agent. No agent has agents of its own.
2. Up to 8 agents run at the same time (`agent.max_subagents = 8`).

---

## 2. What exists today

| Piece | Where | What it does |
|---|---|---|
| `spawn` tool | `src/subagent.rs` | Main agent starts a role in a child session; 8 run at once, the rest wait in line |
| `agent` tool | `src/subagent.rs` | `wait`, `send`, `stop`, `list`. A finished agent that gets a `send` starts again **with its history** |
| Roles | `src/agents.rs` | Built in: `explore`, `research`, `plan`, `worker`, `review`. More come from Markdown role files |
| No recursion | `subagent.rs` (`can_spawn: false`) | A subagent cannot spawn. Rule 1 already holds |
| `/team` | `src/team.rs` | A pipeline written in Rust: planner → up to 4 workers → reviewer → summary |
| Isolation | `agent.isolate_workers` | A worker gets its own git worktree; its change comes back as a patch |
| Reports | `subagent.rs` (`report`) | Header with time, tool calls, tokens and files written, then a summary capped at 4000 characters |
| Lessons | `server/verify.rs` (`load_lessons`) | One notes file per project, added to every prompt |

So the tool is **flat**: one boss, helpers one level down, and helpers are named by task type (`worker`, `review`), not by department. There are no directors, no per-department budget and no per-department memory.

---

## 3. The main design decision: the process is code, the judgment is the model's

There are two ways to make the main agent act as a CEO:

- **A. Prompt only.** Tell the main model "you are the CEO: spawn directors, collect plans, dispatch workers, route reviews". The model runs the whole process with `spawn` and `agent`.
- **B. A pipeline in Rust, like `/team`.** The steps, the order, the routing and the limits are code. The model is asked only for judgment at each step: which departments, what the plan is, whether the work is good.

**Recommended: B.** Reasons, all from this codebase:

- The main model is often a weak open model (Qwen 27B on Kaggle). `TOOL_GUIDE` exists because it gets single tool calls wrong. A ten-step protocol across 8 agents is far past what it follows reliably.
- Its context is small (8192 tokens on the Kaggle backend). Eight reports of 4000 characters are about 8000 tokens: they do not fit. Code can cut and merge reports before the CEO reads them.
- File-ownership conflicts ("two workers were given the same file") can be found exactly by code, and only guessed at by a model.
- `/team` already works this way and reuses the session machinery. Company mode is its next version, not a new system.

The free `spawn` tool stays as it is for strong models and small jobs.

---

## 4. The org chart

```
You (owner)
  └─ CEO  = the main chat
       ├─ Product director      what "done" means: acceptance list
       ├─ Engineering director  architecture, work orders, code review
       ├─ Design director       UI and UX (only for tasks with a page or screen)
       ├─ QA director           independent test of the finished work
       ├─ Research director     facts from docs and the web (only when needed)
       └─ Workers 1..n          one work order each, each named after its department
```

Every box under the CEO is a direct child session of the main chat (rule 1). A director "has" workers only on paper: the work order names its department, and the pipeline routes that worker's report to that director.

Directors are read-only: they plan and review, they do not edit. That keeps one owner per file and keeps QA independent of the people who wrote the code.

**Slots.** A director uses one of the 8 places only while it is thinking. Between rounds it is finished and holds none; `agent send` starts it again with its history. So during the work phase nearly all 8 places go to workers.

---

## 5. One run, step by step

`/company <goal>` (name open, see section 9):

1. **Intake.** The decision model writes the task spec, as it does today.
2. **Size gate.** The CEO answers one question: is this a company-sized task? If not, the run falls back to the normal agent. A company costs more than one agent; a typo fix must not start one.
3. **Staffing.** The CEO picks the departments this task needs (at least Engineering and QA).
4. **Kickoff.** The chosen directors run in parallel. Each returns work orders as JSON:
   `{ title, department, files: [...], instructions, done_when }`.
5. **Merge (code).** The pipeline joins the lists and checks ownership: a file named in two work orders is a conflict. Conflicts go back to the CEO for one decision (merge the two orders, or run them one after the other).
6. **Dispatch.** One worker per work order, up to 8 at once, the rest in line. With `isolate_workers`, each in its own worktree.
7. **Review.** Each worker's report goes to its department's director (`agent send`, so the director still knows its own plan). The director answers `APPROVE` or `REWORK: <what>`. Built (T-R1): the director also gets the facts, gathered by Rust. Before the workers start, the company keeps an in-memory copy of every file named in an order; the review shows each order's files against that copy (unchanged, new, deleted, or the changed lines), so new untracked files, folders that are not git repos and files written by bash all show, and the user's own older edits are not blamed on a worker. The project's check (the verify command and changed pages, the same rules and permission ask as a normal run's check, no fix rounds) runs once after the work and its result goes into the review. If the user says no to the check command, or does not answer in time, it is not asked for again in that company run. The check runs even when the user set their own main prompt (which turns off a normal run's extra steps): a company is a mode the user chose, and the check is part of it. A file over 32 KB is compared by a hash per line, so its changed lines still show by number, with the sizes before and after; names written with decorations ("`a.rs`", "a.rs (new)", "a.rs:12") are read as the file they name. One review message is at most 12,000 characters. A director that answers in prose is asked once more for the verdict format.
8. **Rework.** A `REWORK` goes back to the same worker (`agent send`, it keeps its context). At most 2 rounds; after that the CEO decides: accept, or report it as open. After a round the check runs again only if one of the orders' files changed.
9. **QA.** The QA director checks the whole result against the Product director's acceptance list. It runs the tests. The normal after-run checks (verify command, page check, design review, ponytail review) do not run after a company: the run returns before them (`server/run.rs`), so the company's own check in step 7 is the one that runs.
10. **Report.** The CEO tells you what was done, by department: what shipped, what is open, time and tokens per department.

The CEO never reads raw worker output. It reads the merged plan, the conflicts, and each director's verdict: short texts, sized for a small context.

---

## 6. What has to be built

**Phase 1: the pipeline (the feature itself)**
- `src/company.rs`: the ten steps above, built like `team.rs` on `spawn`'s machinery (`start`, `wait_for`, `agent send`).
- Five director roles as built-in `SubagentDef`s, read-only tools.
- A flag on the role so directors are not moved to `small_model` (today every read-only role is; a director's plan decides the whole run).
- Work-order JSON parsing, reusing `team.rs`'s tolerant JSON reader.
- The ownership check, the rework limit and the size gate.
- `/company` command in the TUI and GUI.

**Phase 2: seeing the company** (built 2026-11-21, as the Office view)
- The desktop app's Agents box has an "Office view" button. It opens a cut-open office building: the chat is the CEO on the top floor, each department's director sits in its own office on the middle floor (dark = not staffed), and workers sit at desks on the ground floor in their department's colour, with their files on the name tag. A thought bubble shows each agent's state (working, done, waiting, sent back, reviewing, stopped). A bar shows places busy of `agent.max_subagents`, tokens and time. Clicking a character opens its chat.
- Done without changing `AgentInfo`: the department comes from the role name (`<dept>-director`, `<dept>-worker`; `gui/office.rs`), tokens from the usage events every agent already sends, and "sent back" / "reviewing" from an agent being started again after it finished (`AgentCard::rounds`).
- A plain run (spawned agents, `/team`) gets the same office with no middle floor.
- The final summary already shows tokens per department (Phase 1).

**Phase 3: budget and memory**
- A token budget per department. When it is spent, no new worker starts for it and the CEO is told.
- A notes file per department and project, written after each run and added to that director's prompt. This reuses the lessons mechanism. It is what makes the second run better than the first.

**Not planned: a real tree.** Letting directors spawn their own workers breaks rule 1 and multiplies cost (8 directors × 8 workers = 64 runs). Phase 1 gives the same division of work without it. Revisit only if measured results show directors need live control of their workers.

---

## 7. Costs and risks

- **Tokens.** Every agent run starts with about 2400 fixed tokens (system prompt ~1150, tool list ~1300). A run with 4 directors, 2 rounds each, and 8 workers is about 16 agent runs: roughly 40K tokens before any work is read or written. The size gate (step 2) is what keeps this off small tasks.
- **Rate limits.** 8 parallel runs can hit a provider's limit. The existing retry and fallback apply per agent; the default of 8 may need lowering for free tiers.
- **A bad plan spreads.** A wrong work order sends a worker the wrong way. Mitigations: `done_when` on every order, the director's review, QA at the end.
- **Weak models and JSON.** Directors must return valid work orders. The reader has to be as forgiving as `team.rs`'s, and a director that returns none is asked once more, then left out.
- **Slower for medium tasks.** Kickoff and review add rounds. Expected to pay off only where the work really splits into parts.

---

## 8. How we will know it works

Before building past Phase 1, run the same large tasks three ways: plain agent, `/team`, `/company`. `bench/` has two tasks today (`homepage`, `inventory`); it needs a few more that really split into parts, or the comparison says little. Compare tasks finished, tests passing, tokens and time. Phase 2 and 3 are worth building only if `/company` finishes more than `/team` at a cost that is acceptable.

---

## 9. Open decisions

1. **Pipeline in code (B) or prompt-only CEO (A)?** Recommended: B.
2. **Which departments?** Proposed: Product, Engineering, Design, QA, Research. Security and Docs are easy to add as role files.
3. **Directors on the main model or the small one?** Recommended: main. Their plans decide everything after them.
4. **A new `/company` command, or replace `/team`?** Recommended: a new command first; replace `/team` once the comparison in section 8 says it is better.
   **Decided 2026-11-22: also automatic.** Users don't type commands, so a big project starts a company by itself (`company::auto`, `agent.auto_company`, default on): build work the decision model judges large at ≥ 90%, in words that ask for work, in a top-level chat. Questions, chat and smaller work stay one agent, and the CEO's staffing step can still hand a task back. `/company` still forces it.
