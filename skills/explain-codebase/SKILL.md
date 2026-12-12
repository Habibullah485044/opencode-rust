---
name: explain-codebase
summary: Map an unfamiliar repo: layout, entry points, build/run/test, where to start
description: Use when you or the user are new to a repository, when asked "how does this project work" or "where is X handled", or before a first change in code you have not read. Produces a short map, not a tour of every file.
---
# Explain a Codebase

The output is a map someone can act on in five minutes: what the project is,
how to build, run and test it, what lives where, and where to start for the
common kinds of change. Read only enough to draw that map accurately.

## 1. Read what the authors wrote

- `list` the repo root.
- `read` README, CONTRIBUTING, docs index, and any AGENTS or architecture notes.
- `read` the manifests: `Cargo.toml`, `package.json`, `pyproject.toml`,
  `go.mod`, `pom.xml`, `Makefile`, `justfile`, CI workflow files. They tell you
  the language, the binaries, the scripts and the real test command.

## 2. Find entry points and layers

- `glob` for entry files: `**/main.*`, `src/bin/**`, `src/lib.rs`, `index.*`,
  `app.*`, `server.*`, `cli.*`, `manage.py`.
- `grep` for routes, command registrations, `fn main`, exported handlers.
- `list` the main source folder and name each folder's job in one line.
- `read` large files with `outline: true` to see their functions without
  reading every line.
- For a big repo (hundreds of files, several services), split the mapping:
  `spawn(subagent: explore, task: "map <folder>: purpose, entry points, key types")`
  per area, then merge the answers.

## 3. Trace one real request end to end

Pick the most common thing the project does (a CLI command, an HTTP request, a
UI action) and follow it:
1. Where input arrives.
2. Which functions it passes through (`grep` each call to find the next).
3. Where state is read or written (files, database, network).
4. Where the output is produced.
Write the chain as `file:function` steps. One traced path teaches more than ten
skimmed folders.

## 4. Confirm build, run and test

Run the commands the manifests or CI use, if it is safe and cheap:
`bash("cargo build")`, `bash("cargo test")`, `bash("npm install && npm test")`.
Use `background: true` for slow builds. Record what worked and what failed;
never list a command as working that you did not run.

## 5. Write the map

Keep it under a page:

```
What it is: one or two sentences.
Build / run / test: exact commands, with what you verified.
Layout:
  src/server.rs - HTTP routes and handlers
  src/db.rs     - SQLite storage, migrations
  ...
Request path (example: `app run`): main.rs:main -> cli.rs:run -> ...
Where to start:
  add a CLI command  -> src/commands.rs
  change storage     -> src/db.rs (+ migration in migrations/)
  change the UI      -> src/gui.html
Gotchas: generated files, env vars needed, slow tests, platform quirks.
```

## Done means

- Every path in the map exists (you listed or read it).
- Build/run/test commands are marked verified or not verified.
- One request path is traced with real file and function names.

## Common mistakes

- Describing every file instead of the parts that matter.
- Guessing architecture from folder names without opening the code.
- Copying the README's claims without checking they still match the code.
- Reading the whole repo before writing anything; map first, deepen on demand.
