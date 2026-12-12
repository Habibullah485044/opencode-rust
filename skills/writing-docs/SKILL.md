---
name: writing-docs
summary: Write or update a README and docs with a quickstart that really runs
description: Use when writing or updating a README, a docs page, a setup guide, a config reference or usage examples, or when a code change makes existing docs wrong. Covers audience, structure, verified commands and keeping docs current.
---
# Writing Docs

Docs are for a reader who wants to get something done. Every command in them
must work as written, because the first one that fails costs the reader's trust.

## 1. Know the reader

Before writing, answer in one line each:
- Who reads this? (new user, contributor, operator, API caller)
- What do they need first? (usually: what it is, and how to run it once)
- What do they already know? (do not explain what a terminal is to developers;
  do not assume knowledge of the project's internals)

## 2. Gather the facts from the code

- `read` the manifests for name, version, install method and scripts.
- `grep` for CLI flags, config keys, env vars and default values. Docs that
  list options must match the code, not memory.
- `read` existing docs to keep their tone and avoid contradicting them.

## 3. Structure

A README in this order, dropping sections that do not apply:
1. **What it is:** one or two sentences, and who it is for.
2. **Quickstart:** the shortest path from nothing to a working result, 3-6 steps.
3. **Install:** requirements with versions, install commands per platform.
4. **Usage:** the common tasks, each with one short real example.
5. **Configuration:** a table of keys or env vars: name, default, meaning.
6. **Troubleshooting:** the real errors people hit and the fix for each.
7. **Contributing / license:** links, not essays.

Longer material goes in `docs/` with the README linking to it.

## 4. Verify every command

- Run each command in the quickstart and examples with `bash`, in a clean
  state where possible (fresh clone in a temp folder, new virtualenv).
- Copy real output into examples, trimmed; never invent output.
- Paths, file names and flags must exist: check with `list` and `grep`.
- If a command cannot be run here (needs a server, a key, another OS), mark it
  clearly as not verified in your report, not in the doc.
- For docs with web pages, open them with `check_page` to confirm they render.

## 5. Write it plainly

- Short sentences, active voice, second person ("Run", "Set", "Open").
- One idea per paragraph; code blocks for anything the reader types.
- Specific beats general: "Set `PORT=8080`" not "configure the port".
- Examples short and real: the smallest input that shows the feature.
- No marketing words, no filler intros, no feature lists without examples.

## 6. Keep docs in step with code

- When you change a flag, config key, default, output format or install step,
  `grep` the docs for it and update them in the same change.
- Remove docs for removed features; stale docs are worse than none.
- Note the version a doc applies to when behavior differs between versions.

## Done means

- Every command in the quickstart was run and worked, or is reported as not run.
- Every option, path and default mentioned matches the code.
- A new reader can go from "what is this" to a first result without leaving
  the page.

## Common mistakes

- A quickstart that skips a required step the author already had installed.
- Documenting options from memory that the code renamed months ago.
- Huge examples that hide the one line that matters.
- Writing docs for the author instead of the reader.
- Changing code and leaving the README describing the old behavior.
