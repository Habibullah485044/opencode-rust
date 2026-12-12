---
name: security-review
summary: Find secrets, injection, auth and dependency security problems in a project
description: Use when the user asks for a security review or audit, before shipping something that handles user input, auth or money, or when a code review turns up a security smell. Covers how to look, what to run and how to report.
---
# Security Review

Find the ways an attacker, a careless user or a leaked file could hurt the
project, and give a fix for each. Never make the problem worse while looking.

## Ground rules

- Never print, copy or send a secret value. Report where it is and its type
  ("AWS key in config/prod.env:3"), masked: first 4 characters at most.
- Never send project data to an outside service to "check" it.
- Do not exploit what you find against live systems. Show the path in code.

## 1. Map the attack surface

- `read` README and manifests; `list` the source tree.
- `grep` for entry points: HTTP routes, CLI args, file readers, message
  handlers, webhooks, anything that takes outside input.
- Note where data crosses a trust boundary: user to server, server to shell,
  server to database, server to another URL.

## 2. Secrets

- `grep` for patterns: `api[_-]?key`, `secret`, `password`, `token`,
  `BEGIN .*PRIVATE KEY`, `AKIA`, `sk-`, `ghp_`, connection strings with `@`.
- Check config files, `.env*`, test fixtures, CI files, notebooks.
- Check history: `bash("git log -p -S 'password' --all")` for a few key terms.
  A secret removed in a later commit is still leaked; it must be rotated.
- Check `.gitignore` covers `.env` and local config.

## 3. Injection and input handling

- **Shell:** user data passed to `bash -c`, `os.system`, `exec`, `Command` with
  a shell string. Fix: pass arguments as a list, never build a shell string.
- **SQL:** queries built with string formatting. Fix: parameterized queries.
- **Path traversal:** user input joined into a file path. Fix: canonicalize and
  check the result stays inside the allowed root; reject `..`.
- **SSRF:** server fetches a URL the user supplies. Fix: allowlist hosts, block
  private and loopback ranges, do not follow redirects blindly.
- **Unsafe deserialization:** `pickle`, `yaml.load` without a safe loader,
  Java/PHP object deserialization of untrusted data.
- **HTML output:** user text written into pages without escaping.

## 4. Auth and authorization

- Every route that changes or reads private data checks who is calling.
- Checks happen on the server, not only in the UI.
- Object access checks ownership (user A cannot load user B's record by id).
- Passwords hashed with a slow hash (argon2, bcrypt, scrypt), never plain or MD5/SHA1.
- Sessions and tokens expire; logout invalidates them.

## 5. Dependencies and defaults

Run the ecosystem's audit through `bash`:
- Rust: `cargo audit` (install with `cargo install cargo-audit` if missing, ask first)
- Node: `npm audit --omit=dev`
- Python: `pip-audit`
Record each advisory id, package, installed and fixed version.

Unsafe defaults to look for: debug mode on, CORS `*` with credentials, servers
bound to `0.0.0.0` without need, TLS verification turned off, permissive file
modes, verbose errors returned to users.

## 6. Report

One entry per finding, most severe first:

```
[high] Path traversal - src/files.rs:88
Input: ?name= from the download route is joined to the upload dir unchecked.
Impact: any file the server can read is downloadable (../../etc/passwd).
Fix: canonicalize, then require the path to start with the upload dir.
```

Severity: **critical** (remote takeover, leaked live secret), **high** (data
access across users, injection), **medium** (needs unusual conditions),
**low** (hardening). End with what you checked and what you did not.

## Common mistakes

- Pasting the found secret into the report.
- Reporting scanner output without checking it is reachable.
- Skipping git history because the current tree is clean.
- Treating a UI-only check as authorization.
