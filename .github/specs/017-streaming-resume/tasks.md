# Tasks: Streaming Resume

**Status**: Ratified 2026-12-25. The probe did not
prove replay, so Q-006 governs: observability only.
One cycle, one pull request, one signed commit. The
live check in T006 runs after merge and deploy.

- [x] T001 Write the live probe kit outside the repository
      (one-off script, scratch): baseline row shapes,
      resubscribe per cursor kind, stale and zero
      cursor, unknown session.
- [x] T002 Run the probe live and record the verdict
      in spec.md: NOT PROVEN, no append replay after
      any cursor, field paths proven.
- [x] T003 Sequence summary over accepted rows in
      `forward_rows`, logged once when a headed web
      subscription ends; no text, no behavior change.
- [x] T004 Unit test over the proven row shapes:
      empty summary, delta ordinals, both
      `chat_event_seq` nestings, sequence regression.
- [x] T005 MADR 0013 accepted with the Q-006 outcome;
      spec and plan record the probe evidence.
- [ ] T006 Format, clippy, full suite, coverage gate.
      One signed commit, branch CI green on the exact
      head before the PR opens; live sequence-summary
      check after merge and deploy.
