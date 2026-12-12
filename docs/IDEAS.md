# Feature ideas (picked 2026-11-04)

Both build on the brain view (`/brain`, `src/brain.html`) and the `Trace` event.

## 1. Reflexes: the agent grows its own nervous system

Seen live: DeepSeek sent the same cut-off `write` six times until the run timed
out. A person stops after the second burn.

- The agent watches its own failures. When the same kind of failure repeats, it
  makes a **reflex**: a small rule that acts in code *before* the model is asked
  again. Examples: same tool error twice → stop and say exactly what is wrong;
  a write too big for the model's output limit → split it; web search failed
  3× → fetch a known site instead.
- Reflexes run in code, so the model cannot ignore them (unlike the text
  "lessons" in `verify.rs::load_lessons`).
- A new reflex is replayed against old failed runs before it is kept.
- Each reflex shows on the brain map as a new nerve that fires live, with a
  count of runs it saved. The user can approve, edit or delete it.

## 2. Brain surgery: steer the agent mid-thought

- A **pause** button on the brain view stops the run before its next step and
  shows the model's plan ("next: write index.html in one go").
- The user drags the signal to another organ, or types a one-line correction
  ("search first"), and the run continues from there.
- Today the user can only approve or deny a tool call; this changes the
  decision itself.
