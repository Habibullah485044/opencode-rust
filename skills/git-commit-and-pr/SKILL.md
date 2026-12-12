---
name: git-commit-and-pr
summary: Stage only related files, write clear commit messages and PR descriptions
description: Use when finishing work into git: making a commit, splitting changes into commits, pushing a branch, or writing a pull request description. Covers what to stage, message format and what never to do without asking.
---
# Git Commit and PR

A good commit holds one logical change, contains nothing unrelated, and has a
message that tells a future reader why it happened.

## 1. Look before staging

- `bash("git status")`: what is modified, new, deleted.
- `bash("git diff")` and `bash("git diff --staged")`: read the actual changes.
- `bash("git branch --show-current")`: if on the main branch and the user wants
  a PR, create a branch first: `git switch -c <short-topic-name>`.
- `bash("git log --oneline -10")`: match the repo's existing message style.

## 2. Stage only what belongs

- Stage by path: `git add src/parser.rs tests/parser_test.rs`. Avoid
  `git add -A` and `git add .` unless you have read every file they would add.
- Leave out unrelated edits, even small ones; mention them to the user.
- To split one file's changes, ask the user or make two commits by editing in
  order; interactive staging is not available.
- Check `bash("git diff --staged --stat")` before committing.

## 3. Never commit

- Secrets: `.env`, keys, tokens, credentials, private certificates. If one is
  already staged, unstage it and tell the user. If one is in history, it must
  be rotated; say so.
- Build output and junk: `target/`, `node_modules/`, `dist/`, `__pycache__/`,
  `.DS_Store`, logs, editor folders, large binaries. Add them to `.gitignore`
  if missing (ask first if the file is shared).
- Files the user did not ask you to touch.

## 4. Write the message

```
Fix token refresh at exact expiry time

Requests made in the same second a token expired were sent with the
old token and failed with 401. Compare with <= so the refresh runs.
Adds a test for the boundary.
```

- Subject: imperative ("Add", "Fix", "Remove"), at most 72 characters, no
  trailing period.
- Blank line, then a body that says why, and anything a reviewer must know.
- Follow the repo's convention if it uses prefixes (`feat:`, `fix(api):`).
- Pass multi-line messages with a heredoc or `-F file`, not many `-m` flags
  that may lose formatting.

## 5. Push and open the PR

- Push the branch: `git push -u origin <branch>`.
- Never `--force`, never rebase or amend commits already pushed to a shared
  branch, never push to main directly, unless the user asked in this chat.
- If a hook fails, fix the cause; do not skip hooks.
- If `gh` is installed, `gh pr create --title "..." --body-file pr.md`.

PR description:

```
## What
One paragraph: the change, in user-visible terms.

## Why
The problem or request it answers. Link the issue.

## How tested
Exact commands run and their result; manual checks done.

## Risks
What could break, migrations, config changes, follow-ups.
```

## Done means

- `git status` is clean or shows only files deliberately left out.
- `git log -1` shows the message you intended.
- The report names the commit hash, branch, and PR URL if one was opened.

## Common mistakes

- `git add -A` sweeping in debug files and secrets.
- A subject like "update files" or "fixes".
- One commit mixing a refactor, a fix and a formatting pass.
- Force-pushing over a teammate's work.
