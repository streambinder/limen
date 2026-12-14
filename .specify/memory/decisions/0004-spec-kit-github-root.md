# Move the Spec Kit project root inside .github

## Status

Accepted. Proposed on 2026-12-14, ratified by the repository owner
on 2026-12-14.

## Context and Problem Statement

The repository uses GitHub Spec Kit v1.2.2 with the `generic`
integration, adopted by ADR 0001 with the framework layout: the
Spec Kit project root is the repository root, so `.specify/` and
`specs/` sit in the repository root, next to the CI directory
`.github/`. The root carries 16 tracked top-level entries, two
of which are method artifacts. The owner wants the method
artifacts together inside `.github/`.

Unciae AGENTS.md §25, the canonical standard this constitution
derives from, is already amended and merged (unciae master
59283c0, PR #235, 2026-12-14): the Spec Kit project root is
`.github/`, the feature artifacts live in
`.github/specs/NNN-<short-name>/`, the decision register lives
in `.github/.specify/memory/decisions/`, and the constitution
lives in `.github/.specify/memory/constitution.md`. The root
layout is superseded; it is not an alternative.

The praeludium pilot (spec 014, ratified 2026-12-14) proved the
move on the same scaffolding: this repository's scripts,
commands, templates, `integration.json`, and `init-options.json`
are byte-identical to the pilot's. The investigation for this
decision ran the script checks on a temporary copy of this
repository (spec 003, L1–L15); the CLI checks transfer from the
pilot (L16) and are re-run at implementation.

The sharpest edge of the move: a scaffolding refresh with
`specify init --here --force` run from the repository root
recreates a blank root `.specify/`, leaving two Spec Kit
projects in one repository. A refresh runs only from inside
`.github/`.

## Considered Options

1. Keep the root layout. The cycle works as today and costs
   nothing. The stated goal fails: the method artifacts stay
   split across the repository root.
2. Move `.specify/` and `specs/` together inside `.github/`,
   with `git mv`, in one commit, and no content change to any
   managed file. The scripts resolve the new project root
   through the script-location fallback (L1–L3); the next
   feature number follows the moved `specs/` (L5); the lint
   exclusion regular expression already matches the moved paths (L12).
   The constitution is amended to record the new root, the
   bootstrap rule, the root distinction, and the refresh
   prohibition, and moves from 2.0.0 to 2.1.0.
3. Move `.specify/` only and leave `specs/` at the repository
   root. `create-new-feature.sh` hardcodes `SPECS_DIR` to
   `$REPO_ROOT/specs`, so it would create a new
   `.github/specs/` and number the next feature 001, while
   the two existing feature directories stay at the root.
   The numbering splits. The goal fails.
4. Keep `.specify` at the root as a symlink into `.github/`.
   `init-options.json` records `allow_symlinks: false`, and
   the bootstrap hierarchy must stay non-symlinked below the
   trusted project root. The configuration forbids it.
5. Patch the managed files so that `specs/` stays at the root
   while `.specify` moves. Every CLI refresh overwrites the
   patched scripts and commands, and the patch has to be
   re-applied at every upgrade. ADR 0001 already rejected
   fighting the framework for no functional gain.

## Decision Outcome

Chosen option: option 2.

The repository moves `.specify/` to `.github/.specify/` and
`specs/` to `.github/specs/` with `git mv`, in one commit, with
no content change to any managed file. `integration.json` and
`init-options.json` stay unchanged. The `.gitignore` inside
`.specify/` moves with the directory and still excludes
`feature.json`. The constitution is amended through
`/speckit.constitution` to version 2.1.0. The CLI stays at
1.2.2, pinned by ADR 0001. The command files are not edited:
their `.specify` references stay valid as
project-root-relative paths.

Justification: option 1 misses the stated goal. Options 3 and
4 fail by code reading and by configuration. Option 5 is a fork
at every upgrade. Option 2 is the only one that reaches the
goal without changing any managed file, and it is the layout
the amended §25 names as canonical.

## Consequences

- Positive: every method artifact lives under `.github/`;
  the repository root loses exactly two entries, from 16 to 14.
- Positive: no managed file changes content, so no upgrade
  path is forked.
- Positive: the layout matches the amended §25, so the
  constitution and the canonical standard agree.
- Negative: a new session discipline is required. CLI
  commands run from inside `.github/` or with
  `SPECIFY_INIT_DIR=.github`; scripts run as
  `.github/.specify/scripts/bash/...` from the repository
  root; `SPECIFY_FEATURE_DIRECTORY` takes a
  project-root-relative value or an absolute path, never a
  repository-root-relative value. A refresh from the
  repository root silently recreates the old layout, and the
  constitution prohibits it.
- Negative: the scripts return `.github/` as `REPO_ROOT`,
  while the code, the tests, and the Git operations use the
  repository root. A session must never run `cargo test`,
  `cargo fmt`, or a Git command with `.github/` as its working
  directory on the strength of `REPO_ROOT` alone.
- Neutral: the CLI stays at 1.2.2. The newer release reported
  by the praeludium pilot is a separate decision.
