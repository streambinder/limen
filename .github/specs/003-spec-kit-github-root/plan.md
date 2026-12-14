# Implementation Plan: Spec Kit Project Root Inside .github

**Feature Branch**: `feat/003-spec-kit-github-root-impl`

**Created**: 2026-12-14

**Status**: Draft

## Summary

Move the Spec Kit project root inside `.github/`: `.specify/`
becomes `.github/.specify/` and `specs/` becomes
`.github/specs/`, with `git mv` and no content change to any
managed file. The constitution is amended to 2.1.0 and records
the project root, the bootstrap rule, the root distinction,
and the refresh prohibition. The push workflow comment names
the moved paths. The unciae §25 amendment is already merged
(unciae master 59283c0, PR #235), so FR-12 is satisfied
before the implementation starts. The move follows the
praeludium pilot (spec 014, closed, master 225bc59).

## Phase 1: Constitution amendment and workflow comment

- Amend the constitution (`.specify/memory/constitution.md`)
  to version 2.1.0 through `/speckit.constitution`, before
  the move, so the amended text rides along with the rename
  in the same commit:
  - The Spec Kit project root is `.github/`. The decision
    register is `.github/.specify/memory/decisions/`.
    The register path in the Specification Cycle constraint
    moves from `.specify/memory/decisions/` to the new path.
  - Bootstrap: CLI commands run from inside `.github` or
    with `SPECIFY_INIT_DIR=.github`; scripts run as
    `.github/.specify/scripts/bash/...` from the repository
    root; `SPECIFY_FEATURE_DIRECTORY` takes a
    project-root-relative value such as `specs/003-x`, or
    an absolute path, never a repository-root-relative value.
  - Root distinction: the scripts return `.github` as
    `REPO_ROOT`; the code, the tests, and the Git
    operations use the repository root. No `cargo` or Git
    command runs with `.github` as its working directory
    on the strength of `REPO_ROOT` alone.
  - Refresh prohibition: `specify init --here` runs only
    from inside `.github`, never from the repository root.
  - The version line moves from 2.0.0 to 2.1.0, with the
    amendment date 2026-12-14.
- Update the comment in `.github/workflows/push.yml` to name
  the moved paths (`.github/.specify/...` and
  `.github/specs/...`). The exclusion regular expression
  stays unchanged: it already matches the moved paths as
  substrings.
- No other authored file changes. The command files, the
  scripts, the templates, `integration.json`,
  `init-options.json`, and the moved `.gitignore` keep their
  content: their paths are relative to the project root.

## Phase 2: The move

- One commit, `git mv` only plus the two content changes of
  Phase 1, so the constitution and the workflow comment each
  appear in exactly one commit of the pull request:
  - `git mv .specify .github/.specify`
  - `git mv specs .github/specs`
- The move includes this specification, 003, which
  relocates with the rest of the tree. The repository root
  loses exactly two tracked entries, `.specify` and `specs`.
- No application code, test, or seed data changes. The CLI
  stays at 1.2.2, pinned by ADR 0001. No new ignore rule is
  added at the repository root.

## Phase 3: Verification

- Re-run the script and CLI checks on the real branch, in
  the moved layout, as the investigation did on the
  temporary copy (spec Clarifications, L1–L16):
  - `check-prerequisites.sh --json --paths-only` from the
    repository root and from inside `.github` resolves
    `REPO_ROOT` to `.github`.
  - `create-new-feature.sh --json --dry-run` reports the
    next number after the highest number in
    `.github/specs/`; a real probe creation lands in
    `.github/specs/` and is deleted before the merge.
  - `setup-plan.sh`, `setup-tasks.sh`,
    `resolve-template.sh`, and `check-prerequisites.sh
--json --require-spec --require-tasks --include-tasks`
    pass on the probe feature.
  - `specify integration list` succeeds from inside
    `.github` without any environment variable, and from
    the repository root with `SPECIFY_INIT_DIR=.github`.
  - A refresh run from inside `.github` on a disposable
    copy preserves the ratified constitution text and
    creates no root `.specify/`.
- Confirm `git ls-files` lists no tracked path under
  `.specify/` or `specs/` at the repository root, and
  `git log --follow` on a moved spec shows the move as a
  rename.
- Run the continuity test (FR-13): a fresh session resumes
  from the repository files alone and completes a scoped
  change with verifications.
- Run the local gate before the push: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  and prettier on the changed Markdown files. Then watch
  the pull request CI green (lint, rust, mypy, pytest).

## Commit plan

- One commit for the plan, one for the tasks, one for the
  implementation. Phases 1 and 2 land in a single
  implementation commit, because the constitution must
  appear in exactly one commit: amending it before the move
  in a separate commit would touch the same file twice.
- The implementation pull request merges only on green CI,
  with `gh pr merge --rebase`. The converge step runs after
  the merge, as a separate pull request.
