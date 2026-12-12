---
name: performance-tuning
summary: Make code faster by measuring, finding the hot spot and keeping only wins
description: Use when something is slow (a command, a page, a query, a build, a test suite) or the user asks to speed it up or cut memory use. Covers measuring, profiling, changing one thing at a time and reporting numbers.
---
# Performance Tuning

Speed work without numbers is guessing. Measure, find where the time goes,
change one thing, measure again, keep it only if it wins and stays correct.

## 1. Define the target

- Which operation, on which input, on which machine is slow?
- How slow is it now, and what would be good enough?
- Write both in `todo` so you know when to stop.

## 2. Build a repeatable measurement

- Use a fixed input (save it to a file) and a release build:
  `cargo build --release`, production bundle, optimized Python settings.
- Time it several runs and take the median:
  - any command: `hyperfine 'cmd'` if installed, else a loop with `time`
  - Rust: `cargo bench` (criterion) or a timed example binary
  - Node: `node --cpu-prof script.js` or `console.time` around the call
  - Python: `python -m timeit` or `time.perf_counter()` around the call
  - SQL: `EXPLAIN ANALYZE` (Postgres) or `EXPLAIN QUERY PLAN` (SQLite)
  - Web page: `check_page` and the browser tools to load it, plus the network
    and asset sizes in the build output
- Note noise: if runs vary by more than 5-10%, close other work or use more runs.
- Record the baseline: median, min, max, and memory if relevant.

## 3. Find the hot spot

Profile before changing anything:
- Rust: `cargo flamegraph`, `perf record` / `perf report` on Linux, or timing
  logs around suspect sections.
- Node: `node --prof` then `node --prof-process`, or `--cpu-prof`.
- Python: `python -m cProfile -s cumtime script.py`, or `py-spy record`.
- Go: `go test -cpuprofile` and `go tool pprof`.
Read the top entries. Usual culprits: work repeated inside a loop, N+1
queries, missing index, needless allocation or cloning, reading a file many
times, sync I/O on a hot path, a slow regex compiled per call.

## 4. Change one thing

- Pick the biggest hot spot. Make one change with `edit`.
- Run the tests to prove behavior is the same.
- Re-run the measurement exactly as before.
- Faster by more than the noise: keep it. Not faster: revert it, even if it
  "should" help.
- Repeat until the target is met or the remaining hot spots are not worth it.

## 5. Watch the costs

- Memory: a cache that makes it fast may make it huge. Measure peak memory
  (`/usr/bin/time -v`, Task Manager, `tracemalloc`).
- Correctness: caches need invalidation; parallel code needs the same results
  as serial code on the same input.
- Readability: a 2% win that makes code obscure is usually not worth keeping.

## 6. Report

```
Operation: `app index ./big-repo` (12k files), release build, 10 runs
Before: median 8.4 s (min 8.1, max 9.0), peak 410 MB
After:  median 2.1 s (min 2.0, max 2.3), peak 430 MB
Changes kept:
  1. Compile ignore globs once instead of per file (-4.9 s)
  2. Read file metadata in parallel (-1.4 s)
Tried and reverted: buffered writer for the index (no measurable change)
Tests: cargo test - all pass
```

## Common mistakes

- Optimizing before profiling, then speeding up code that was 1% of the time.
- Measuring a debug build.
- Several changes at once, so nobody knows which helped.
- Reporting "much faster" with no numbers.
- Breaking behavior for speed and not running the tests.
