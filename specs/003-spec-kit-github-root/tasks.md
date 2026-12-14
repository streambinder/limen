# Tasks: Spec Kit Project Root Inside .github

**Feature Branch**: `feat/003-spec-kit-github-root-impl`

**Created**: 2026-12-14

**Status**: Draft

## Phase 1: Constitution amendment and workflow comment

- [ ] T001 Amend the constitution to version 2.1.0: project
      root `.github/`, decision register
      `.github/.specify/memory/decisions/`
- [ ] T002 Record the bootstrap rule in the constitution:
      CLI from inside `.github` or with
      `SPECIFY_INIT_DIR=.github`, scripts as
      `.github/.specify/scripts/bash/...`, project-root-relative
      or absolute `SPECIFY_FEATURE_DIRECTORY`
- [ ] T003 Record the root distinction in the constitution:
      scripts return `.github` as `REPO_ROOT`, code, tests,
      and Git operations use the repository root
- [ ] T004 Record the refresh prohibition in the
      constitution: `specify init --here` only from inside
      `.github`, never from the repository root
- [ ] T005 Update the comment in `.github/workflows/push.yml`
      to name the moved paths, regular expression unchanged

## Phase 2: The move

- [ ] T006 `git mv .specify .github/.specify`, no content
      change to any managed file
- [ ] T007 `git mv specs .github/specs`, no content change
      to any spec file, 003 included
- [ ] T008 Confirm the repository root loses exactly two
      tracked entries, `.specify` and `specs`
- [ ] T009 One implementation commit: the move plus the
      Phase 1 content changes

## Phase 3: Verification

- [ ] T010 Script checks on the real branch: prerequisites
      resolve `REPO_ROOT` to `.github` from the repository root
      and from inside `.github`
- [ ] T011 Probe feature: dry-run reports the next number,
      real creation lands in `.github/specs/`, probe deleted
      before the merge
- [ ] T012 Plan, tasks, template, and prerequisites checks
      pass on the probe feature
- [ ] T013 CLI checks: `specify integration list` succeeds
      from inside `.github` and from the repository root with
      `SPECIFY_INIT_DIR=.github`
- [ ] T014 Refresh on a disposable copy preserves the
      ratified constitution and creates no root `.specify/`
- [ ] T015 `git ls-files` shows no tracked path under
      `.specify/` or `specs/` at the root; `git log --follow`
      shows the move as a rename
- [ ] T016 Continuity test: a fresh session resumes from the
      repository files alone and completes a scoped change
- [ ] T017 Local gate green: fmt, clippy, test, prettier on
      the changed Markdown files
- [ ] T018 Implementation pull request open, CI green
      (lint, rust, mypy, pytest), merged with rebase
