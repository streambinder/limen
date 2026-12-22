# Tasks: DM Registry

**Status**: Ratified 2026-12-22. One cycle, one pull
request, one signed commit. The live check in T009
runs after merge and deploy.

- [x] T001 Parse `SHIM_DM_<NAME>` declarations and
      `SHIM_DM_<NAME>_PROMPT` companions in config with the
      model declaration grammar exactly, shared parser
      preferred: flat lowercase suffix, duplicate in any
      case, prompt without DM, empty prompt, and duplicate
      prompt all refuse startup; refuse `SHIM_DM_CHANNEL`.
- [x] T002 Collision checks: DM against declared models at
      parse time, DM against discovered default in scope
      validation.
- [x] T003 Scope validation accepts DM names over the union
      namespace with model scope semantics unchanged:
      lowercased names, unscoped reaches all, empty scope
      authorizes nothing, unknown names refuse startup.
- [x] T004 Decisions resolution over DM names with Q-001
      and Q-002 semantics: case-insensitive request names,
      lowercase echo, omitted-name precedence over reachable
      DMs analogous to models; implicit DM path unchanged
      when no DM is declared.
- [x] T005 Per-session serialization locks replacing the
      single DM lock.
- [x] T006 Tests: parser matrix equal to the model matrix
      (prompt companion cases included), collisions, scope,
      resolution, denial, locking, zero-configuration
      regression.
- [x] T007 Docs: configuration, capabilities, limitations.
- [x] T008 MADR 0012 accepted on ratification; spec status
      updated.
- [ ] T009 One signed commit, branch CI green on the exact
      head before the PR opens; live verification after
      merge and deploy.
