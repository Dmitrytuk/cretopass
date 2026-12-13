---
description: Record this session's lessons and apply their prevention items
---

Run the learning loop for the current session, in order:

1. Summarise the non-trivial error(s), unexpected behaviour, or hard-won
   fix(es) from this session — a build/test failure fixed on a later attempt,
   a reversed decision, a silent assumption, or an "everything succeeded but
   the result was broken" incident.
2. Invoke the `lesson-logger` subagent, passing that summary, to record the
   lesson in `learning/` and update `learning/INDEX.md`.
3. After `lesson-logger` finishes, invoke the `lesson-executor` subagent to
   apply the recorded prevention items (edit `docs/conventions/rust_coding_rules.md`,
   add roadmap tasks, or flag `docs/conventions/rust_ownership_rules.md`
   changes for review).

Report what was recorded and what was applied.