---
name: refactoring
summary: Change code structure without changing behavior, in small tested steps
description: Use when the user asks to clean up, restructure, split, rename, extract or simplify code, or when a change you need is blocked by tangled code. The goal is the same behavior with a better shape.
---
# Refactoring

A refactor changes how code is built, never what it does. If behavior changes,
it is no longer a refactor; it is a feature or a fix and must be reported as one.

## 1. Pin the behavior first

- Find the tests that cover the code: `grep` for the function and module names
  in test folders.
- Run them now and keep the result: `bash("cargo test")`, `bash("npm test")`,
  `bash("pytest -q")`. A red suite before you start must be reported, not hidden.
- If coverage is thin, add characterization tests first: call the code with
  real inputs and assert what it returns today, even if today's answer looks odd.
- Commit or note the green baseline so every later step can be compared to it.

## 2. Plan the steps

Write the steps in `todo`. Each step is one kind of change:
- rename a symbol
- extract a function or module
- inline something used once
- move code to another file
- replace duplicated blocks with one shared function
- simplify a condition

Order them so each leaves the code compiling and the tests green.

## 3. Do one step at a time

For each step:
1. Make the change with `edit` (use `grep` first to find every use of a name
   you rename; check strings, docs and config too).
2. Build and run the tests.
3. Green: mark the step done and, if the user wants commits, commit it alone
   with a message like "Extract parse_header from read_request (no behavior change)".
4. Red: undo or fix that one step before going on. Do not stack a second step
   on a broken first one.

## 4. Keep the public surface

- Do not change public function signatures, CLI flags, file formats, HTTP
  routes, config keys or error messages unless the user asked.
- If a public name must move, keep the old one as a thin forwarder and say so.
- Keep log and output text identical when other tools may parse it.

## 5. Stop when behavior changes

If a step needs a behavior change (a bug you would have to fix, a test that
must be rewritten to pass), stop. Report:
- the step,
- what behavior would change,
- the options (keep the old behavior, or change it as a separate fix).
Let the user choose with `ask_user`.

## Done means

- Same tests pass as at the baseline, plus any new characterization tests.
- Build and linter are clean.
- `bash("git diff --stat")` shows only files the plan named.
- The report lists each step and states "no behavior change", or names the
  exceptions the user approved.

## Common mistakes

- Refactoring and fixing bugs in the same step, so neither can be checked.
- Big-bang rewrites that stay red for an hour.
- Renaming with a blind find-and-replace that hits strings and comments.
- Deleting "unused" code without grepping for dynamic uses (reflection,
  config strings, templates, other crates or packages).
- Rewriting tests to match the new code instead of keeping them as the guard.
