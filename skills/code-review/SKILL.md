---
name: code-review
summary: Review a diff or files yourself and report bugs by severity with fixes
description: Use when the user asks you to review a change, a branch, a pull request or a set of files, or when you want to check your own finished change before reporting it. This is doing the review, not asking someone else for one.
---
# Code Review

A review finds the problems that will hurt users or the next developer. It
is not a style pass. Every finding names a place, a reason and a fix.

## 1. Get the change

- Uncommitted work: `bash("git status")`, `bash("git diff")`, `bash("git diff --staged")`.
- A branch: `bash("git log --oneline main..HEAD")` and `bash("git diff main...HEAD")`.
- Plain files: `read` them; use `outline: true` first for big ones.
- Read the stated goal (issue, PR text, user's request). You review against
  what the change is meant to do.

## 2. Read the context, not just the hunks

- For every changed function, `grep` its name to find callers and tests.
- Read the callers. A correct function called wrongly is still a bug.
- Read the types and structs it touches, and any config it reads.
- For a large diff, `spawn(subagent: explore, task: "...")` to map callers of
  each changed symbol while you read the core change.

## 3. Check, in this order

1. **Correctness:** does it do what the goal says? Off-by-one, wrong condition,
   inverted boolean, wrong variable, missing `await`, unhandled enum case.
2. **Edge cases:** empty input, one item, very large input, unicode, missing
   file, concurrent calls, timeouts, Windows paths.
3. **Error handling:** errors swallowed, `unwrap` or bare `except` on input the
   user controls, error messages that hide the cause, partial writes left behind.
4. **Security:** user input reaching a shell, SQL, file path or URL; secrets in
   code or logs; missing permission checks. Use the `security-review` skill if
   anything here looks wrong.
5. **Tests:** does a test cover the new behavior and the bug it fixes? Would
   that test fail without the change? Run them: `bash("cargo test")`,
   `bash("npm test")`, `bash("pytest")` as the project uses.
6. **Names and structure:** misleading names, dead code, duplicated logic that
   will drift. Only when it affects understanding.

## 4. Report

Order findings by severity. Each one:

```
[must-fix] src/session.rs:142 - token refresh is skipped when expiry == now,
so requests at the boundary fail with 401. Fix: use `<=` instead of `<`.
```

Groups:
- **must-fix:** bugs, data loss, security holes, broken tests, behavior that
  contradicts the goal.
- **should-fix:** missing tests, weak error handling, risky edge cases.
- **nits:** small clarity points. Keep this list short or empty.

End with a one-line verdict: ready, ready after must-fixes, or needs rework,
and what you ran (tests, build) to support it.

## Done means

- You read every changed line and the callers of every changed function.
- Every finding has file:line, why it matters and a concrete fix.
- Must-fix items are separated from nits.
- You state which checks you ran and which you did not.

## Common mistakes

- Reviewing only the diff hunks and missing the broken caller.
- Bikeshedding formatting, brace style or naming taste the formatter or
  project already decides.
- Vague findings ("this could be cleaner") with no fix.
- Calling it ready without running the tests.
- Burying one real bug under twenty nits.
