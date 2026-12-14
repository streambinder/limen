# Feature Specification: Spec Kit Project Root Inside .github (Root del progetto Spec Kit dentro .github)

**Feature Branch**: `feat/003-spec-kit-github-root`

**Created**: 2026-12-14

**Status**: Ratified on 2026-12-14 by the repository owner.

**Input**: User description: «Spec in bozza + PR di spec per lo
spostamento Spec Kit in .github. NON implementare, NON mergiare.»

## Clarifications

### Session 2026-12-14

- The current layout is Spec Kit 1.2.2, integration `generic`,
  pinned by ADR 0001. The Spec Kit project root is the repository
  root: `.specify/` and `specs/` sit in the repository root, and
  `.github/` holds only CI, linters, Dependabot, and workflows.
  Two cycles are complete: `001-scoped-api-keys` and
  `002-dual-credentials`. The next feature number is 003.
- Spec Kit is directory-scoped. The project is the directory that
  contains `.specify/`. The scripts resolve that directory as the
  project root. The CLI resolves it from the working directory or
  from `SPECIFY_INIT_DIR`.
- The move under test is: `.specify/` becomes
  `.github/.specify/`, and `specs/` becomes `.github/specs/`. The
  repository root loses two entries. No managed file changes
  content to move, because the managed paths are relative to the
  project root.
- The investigation ran from scratch on 2026-12-14 in a temporary
  copy (`/tmp/limen-spec-kit-test`, `git archive` of master
  1e7c890, plain `mv`, no `.git`), with the scripts run through
  `bash`. The test IDs below are the evidence. The temporary copy
  is deleted after the cycle; the evidence is this section.
- The Spec Kit CLI is not installed on this machine, so the CLI
  checks are not reproduced here (L16). The scaffolding is
  byte-identical to the praeludium pilot's (see below), so the
  pilot's CLI evidence transfers; the implementation re-runs the
  CLI checks on the real branch.
- L1: `check-prerequisites.sh --json --paths-only`, run from the
  repository root without any environment variable, through the
  moved path `.github/.specify/scripts/bash/`, with
  `SPECIFY_FEATURE_DIRECTORY=specs/002-dual-credentials`,
  resolves `REPO_ROOT` to `.github` and `FEATURE_DIR` to
  `.github/specs/002-dual-credentials`. Pass.
- L2: the same script, run from inside `.github` without any
  environment variable, resolves the same paths. Pass.
- L3: the same script, run from the repository root with
  `SPECIFY_INIT_DIR=.github`, resolves the same paths. Pass.
- L4: `check-prerequisites.sh --json --require-spec` with
  `SPECIFY_FEATURE_DIRECTORY=.github/specs/002-dual-credentials`
  fails with exit 1: the script joins the relative value to the
  project root `.github` and looks for
  `.github/.github/specs/002-dual-credentials`. Relative values
  resolve under the project root, never under the repository
  root. (With `--paths-only` the script only reports the
  doubled path and exits zero; the failure needs the
  validation pass.) Pass as evidence.
- L5: `create-new-feature.sh --json --dry-run --short-name
probe-move` computes the next number 003 by scanning
  `.github/specs/` and reports
  `.github/specs/003-probe-move/spec.md`. Pass.
- L6: `create-new-feature.sh --json --number 900 --short-name
probe-move` creates `.github/specs/900-probe-move/spec.md`
  from the template and persists `feature.json` as
  `{"feature_directory":"specs/900-probe-move"}`. Pass.
- L7: `check-prerequisites.sh --json --paths-only` with
  `SPECIFY_FEATURE_DIRECTORY=specs/900-probe-move` resolves the
  probe feature. Pass.
- L8: `resolve-template.sh spec-template` returns the spec
  template. Pass.
- L9: `setup-plan.sh --json` copies the plan template to
  `.github/specs/900-probe-move/plan.md`. Pass.
- L10: `setup-tasks.sh --json` returns the tasks template
  content and the template path
  `.github/.specify/templates/tasks-template.md`. It writes no
  file: the agent writes `tasks.md` from the content. This is
  the script behavior in the current layout too.
- L11: `check-prerequisites.sh --json --require-spec
--require-tasks --include-tasks` on the probe feature fails
  with `tasks.md not found`, because L10 writes no file. L11b
  without `--require-tasks` passes. The failure is the expected
  behavior, not a defect of the move.
- L12: the lint exclusion regular expression in `.github/workflows/push.yml`
  (`\.specify/(commands|templates|scripts|workflows|
integrations)/.*` and `\.specify/[^/]+\.json`) matches the
  moved paths as substrings. The constitution and the decision
  register under `.github/.specify/memory/` stay linted, as
  before. The spec files under `.github/specs/` stay linted,
  as before. Pass by regular expression test; CI still has to prove it.
- L13: a fresh `git init` in the moved copy stages every moved
  file. `.github/.specify/.gitignore` still excludes
  `feature.json` (`git check-ignore` confirms). The moved spec
  files stay tracked, and `git add -A -n` lists no path under
  root `.specify/` or `specs/`. Pass.
- L14: the repository root holds 16 tracked top-level entries
  today. The move removes `.specify` and `specs`, leaving 14.
  The gain is two entries, not a minimal root.
- L15: the two other files outside the moved trees that name
  the layout use depth-agnostic globs, so they need no change:
  `.github/linters/.jscpd.json` excludes `**/.specify/
(commands|integrations|scripts|templates|workflows)/**`
  and `.github/linters/biome.json` ignores `!**/.specify`.
  Both still match under `.github/.specify/`. The only file
  outside the moved trees that names the layout with a
  root-anchored path is `.github/workflows/push.yml` (the
  exclusion comment and regular expression, L12).
- L16: the CLI checks are not reproduced on this machine
  (`specify` is not installed). The evidence transfers from
  the praeludium pilot, spec 014, ratified 2026-12-14: the
  pilot ran the same checks against the same CLI version
  (1.2.2) and the same scaffolding. `diff -rq` between the
  two `.specify/` trees shows only the `installed_at`
  timestamps, the constitution text, the decision files, and
  the workflow-registry timestamps as different; the scripts,
  commands, templates, `integration.json`, and
  `init-options.json` are byte-identical. The pilot's CLI
  findings (T12–T17) therefore apply here: `specify check`
  reports the CLI ready; `specify integration list` fails
  from the repository root without an environment variable
  and lists `generic` as installed and default from inside
  `.github` or with `SPECIFY_INIT_DIR=.github`; a refresh
  with `specify init --here --force` from the repository root
  recreates a blank root `.specify/` (the sharpest edge of
  the move), while a refresh from inside `.github` preserves
  the ratified constitution and changes only the
  `installed_at` timestamp. The implementation re-runs these
  checks on the real branch; the transfer is not a substitute
  for the implementation verifications.
- The ten command files hold 92 references to `.specify`.
  Every command instructs the agent to run
  `.specify/scripts/bash/...` from the repository root. That
  literal path no longer exists after the move. The agent must
  run `.github/.specify/scripts/bash/...` instead. The
  references stay valid as project-root-relative paths only
  when the agent treats `.github` as the project root.
- The files that name the layout are: the ten command files,
  four scripts, three templates, and the constitution. The
  constitution names the decision register as
  `.specify/memory/decisions/`. The tasks template names the
  input as `/specs/[###-feature-name]/`. Both are
  project-root-relative, so both stay valid under `.github`.
  No file under `docs/` and no file under `.github/README.md`
  names a Spec Kit path.
- Limen has no `feature.json` anywhere in the checkout: the
  file is machine-local, gitignored, and no session has left
  one behind. Praeludium's stale pointer (003 while the last
  cycle was 013) has no counterpart here. A `feature.json`
  created after the move stores a project-root-relative value
  (L6) and stays excluded by the moved `.gitignore` (L13).
- `create-new-feature.sh` hardcodes `SPECS_DIR` to
  `$REPO_ROOT/specs`, where `REPO_ROOT` is the project root.
  That single line is why the two directories move together:
  the spec directory follows the `.specify` directory.
- Unciae AGENTS.md §25 is already amended and merged (unciae
  master 59283c0, PR #235, 2026-12-14): the Spec Kit project
  root is `.github/`, the feature artifacts live in
  `.github/specs/NNN-<short-name>/`, the register lives in
  `.github/.specify/memory/decisions/`, and the constitution
  lives in `.github/.specify/memory/constitution.md`. The
  amendment also records the bootstrap rule, the root
  distinction, and the refresh prohibition. This cycle cites
  the merged amendment; it proposes no amendment of its own.
  The open §25 question of the praeludium pilot (spec 014,
  Q-1) is closed for limen.

## Hypothesis Challenge

- The problem exists. The repository root carries method
  artifacts in two places, `.specify/` and `specs/`, next to
  the CI directory `.github/`. The owner asked to bring them
  together inside `.github`. The move removes two root entries.
- The assumed cause holds. Spec Kit is directory-scoped, so
  the project root can sit inside `.github`. The scripts prove
  it on this repository: L1, L5, L6, L8, L9, and L11b pass
  without any environment variable, through the script-location
  fallback.
- The alternative of moving only `.specify` and leaving
  `specs/` at the repository root fails by code reading:
  `create-new-feature.sh` sets `SPECS_DIR` to
  `$REPO_ROOT/specs`, so it would create a new `.github/specs/`
  and number the next feature 001, while the two existing
  feature directories stay at the root. The numbering splits.
  This variant is rejected.
- The alternative of a symlink, `.specify` at the root pointing
  into `.github`, fails by configuration: `init-options.json`
  records `allow_symlinks: false`, and the bootstrap hierarchy
  must stay non-symlinked below the trusted project root. This
  variant is rejected.
- The alternative of patching the managed files so that
  `specs/` stays at the root while `.specify` moves fails by
  maintenance cost: every CLI refresh overwrites the patched
  scripts and commands, and the patch has to be re-applied at
  every upgrade. ADR 0001 already rejected fighting the
  framework for no functional gain. This variant is rejected.
- The alternative of keeping the current layout fails the
  stated goal only. It costs nothing and stays fully
  supported. It is the fallback if the owner rejects the
  move or the re-init edge (L16).
- The move is not a fork. No managed file changes content to
  move. The 92 command references stay valid as
  project-root-relative paths. The cost is a new session
  discipline: the agent must treat `.github` as the Spec Kit
  project root and the repository root as the code root, and
  must never run a refresh from the repository root.

## User Scenarios & Testing

### User Story 1 - Run a Spec Kit cycle from the moved layout (Priority: P1)

The owner opens a fresh session on limen after the move
and runs a bounded change through the Spec Kit cycle:
specify, plan, tasks, implement, converge.

**Why this priority**: the cycle is the only use of the moved
layout. If the cycle breaks, the move has no value.

**Independent Test**: a fresh session, with no prior context
except the repository files, creates a probe feature with the
moved scripts, writes its plan and tasks, and resolves its
prerequisites. The probe feature is deleted before the merge.

**Acceptance Scenarios**:

1. **Given** the moved layout, **When** the agent runs
   `create-new-feature.sh --json --dry-run`, **Then** the next
   number follows the highest number in `.github/specs/`.
2. **Given** a probe feature, **When** the agent runs
   `setup-plan.sh` and `setup-tasks.sh`, **Then** the plan
   template lands in the probe directory and the tasks
   template resolves from `.github/.specify/templates/`.
3. **Given** a probe feature with spec, plan, and tasks,
   **When** the agent runs `check-prerequisites.sh --json
--require-spec --require-tasks --include-tasks`, **Then**
   the command exits zero and reports the probe paths.

### User Story 2 - Find every method artifact under .github (Priority: P2)

The owner inspects the repository root and finds no method
artifact outside `.github/`: no `.specify/`, no `specs/`.

**Why this priority**: this is the stated goal of the change.
It is visible without running any tool.

**Independent Test**: `git ls-files` lists no tracked path
that starts with `.specify/` or `specs/`, and lists the moved
paths under `.github/.specify/` and `.github/specs/`.

**Acceptance Scenarios**:

1. **Given** the merged change, **When** the owner lists the
   repository root, **Then** `.specify` and `specs` are absent.
2. **Given** the merged change, **When** the owner runs
   `git log --follow` on a moved spec, **Then** the history
   shows the move as a rename, not a delete plus an add.

### User Story 3 - Refresh the scaffolding in place (Priority: P3)

The owner refreshes the Spec Kit scaffolding after a CLI
release, from inside `.github`, and the ratified constitution
survives the refresh.

**Why this priority**: the refresh is the recurring operation
that the move makes error-prone (L16). It must have one safe
form and one documented prohibition.

**Independent Test**: a refresh run from inside `.github` on
a disposable copy changes only the `installed_at` timestamp
and creates no root `.specify/`.

**Acceptance Scenarios**:

1. **Given** the moved layout, **When** the owner runs
   `specify init --here --force` from inside `.github`,
   **Then** the constitution text is unchanged and no root
   `.specify/` appears.
2. **Given** the moved layout, **When** the owner reads the
   constitution, **Then** it states that a refresh from the
   repository root is prohibited.

### Edge Cases

- What happens when an agent session sets
  `SPECIFY_FEATURE_DIRECTORY` to a repository-root-relative
  path such as `.github/specs/003-x`? The scripts join it to
  the project root and fail with a doubled `.github` (L4).
  The session must use a project-root-relative value such as
  `specs/003-x`, or an absolute path.
- What happens when an agent session runs a CLI command from
  the repository root without `SPECIFY_INIT_DIR`? The CLI
  fails with `Not a Spec Kit project` (L16, pilot evidence).
  The session must run from inside `.github` or export
  `SPECIFY_INIT_DIR=.github`.
- What happens when a session runs `specify init --here` from
  the repository root? The CLI recreates a blank root
  `.specify/` (L16, pilot evidence). The constitution
  prohibits it.
- What happens to `feature.json`? Limen has none today. A
  `feature.json` created after the move stores a
  project-root-relative value (L6) and stays excluded by the
  moved `.gitignore` (L13).

## Requirements

### Functional Requirements

- **FR-1**: The change moves `.specify/` to
  `.github/.specify/` with `git mv`, with no content change
  to any managed file.
- **FR-2**: The change moves `specs/` to `.github/specs/`
  with `git mv`, with no content change to any spec file.
  The move includes this specification, `003-spec-kit-github-
root`, which relocates with the rest of the tree.
- **FR-3**: `integration.json` stays unchanged. Its
  `commands-dir` value `.specify/commands` is relative to the
  project root, so it resolves to `.github/.specify/commands`
  after the move.
- **FR-4**: `init-options.json` stays unchanged, including
  `allow_symlinks: false` and `speckit_version: 1.2.2`.
- **FR-5**: The `.gitignore` inside `.specify/` moves with
  the directory and still excludes `feature.json`. No new
  ignore rule is added at the repository root.
- **FR-6**: The constitution is amended through
  `/speckit.constitution`. The amendment records the decision
  register path as `.github/.specify/memory/decisions/`, the
  Spec Kit project root as `.github/`, and the refresh rule
  of FR-11. The constitution version moves from 2.0.0 to
  2.1.0.
- **FR-7**: `.github/workflows/push.yml` keeps its lint
  exclusion regular expression, which already matches the moved paths
  (L12). Its comment is updated to name the moved paths.
- **FR-8**: The constitution records the agent bootstrap rule:
  CLI commands run from inside `.github` or with
  `SPECIFY_INIT_DIR=.github`; scripts run as
  `.github/.specify/scripts/bash/...` from the repository
  root; `SPECIFY_FEATURE_DIRECTORY` takes a
  project-root-relative value such as `specs/003-x`, or an
  absolute path, never a repository-root-relative value.
- **FR-9**: The constitution records the root distinction:
  the scripts return `.github` as `REPO_ROOT`; the code, the
  tests, and the Git operations use the repository root. An
  agent session must never run `cargo test`, `cargo fmt`, or a
  Git command with `.github` as its working directory on the
  strength of `REPO_ROOT` alone.
- **FR-10**: The change does not upgrade Spec Kit. The CLI
  stays at 1.2.2, pinned by ADR 0001. The newer release
  reported by the praeludium pilot (`specify self check`,
  v1.5.0) is unverified in this repository and stays a
  separate decision.
- **FR-11**: The constitution prohibits `specify init --here`
  from the repository root. A scaffolding refresh runs only
  from inside `.github`.
- **FR-12**: The unciae §25 amendment is already merged
  (unciae master 59283c0, PR #235, 2026-12-14). It names
  `.github/` as the Spec Kit project root. This cycle cites
  that merge; it proposes no amendment of its own.
- **FR-13**: The implementation runs the continuity test: a
  fresh session resumes from the repository files alone and
  completes a scoped change with verifications, as §25
  requires for adoption.
- **FR-14**: The repository root loses exactly two tracked
  entries, `.specify` and `specs`. No other root entry moves.

### Key Entities

- **Spec Kit project root**: `.github/`, the directory that
  contains `.specify/`. It is the root the scripts and the
  CLI resolve. It is not the repository root.
- **Repository root**: the Git root. It holds the code, the
  tests, and `.github/`. It is the root for `cargo`, `git`,
  and the application.
- **Decision register**: `.github/.specify/memory/decisions/`,
  one MADR file per decision. ADR 0004 records this layout.

## Success Criteria

### Measurable Outcomes

- **SC-1**: `git ls-files` lists no tracked path under
  `.specify/` or `specs/` at the repository root, and lists
  every moved file under `.github/.specify/` or
  `.github/specs/`.
- **SC-2**: `git log --follow` on a moved spec shows the move
  as a rename.
- **SC-3**: In the moved layout, `create-new-feature.sh
--json --dry-run` reports the next number after the highest
  number in `.github/specs/`, and a real probe creation lands
  in `.github/specs/` with the template spec.
- **SC-4**: In the moved layout, `setup-plan.sh`,
  `setup-tasks.sh`, `resolve-template.sh`, and
  `check-prerequisites.sh --json --require-spec
--require-tasks --include-tasks` pass on a probe feature
  that holds spec, plan, and tasks.
- **SC-5**: `specify integration list` succeeds from inside
  `.github` without any environment variable, and from the
  repository root with `SPECIFY_INIT_DIR=.github`, and lists
  `generic` as installed and default.
- **SC-6**: A refresh run from inside `.github` on a
  disposable copy preserves the ratified constitution text,
  changes only the `installed_at` timestamp, and creates no
  root `.specify/`.
- **SC-7**: The push workflow is green on the implementation
  pull request: the lint job passes with the moved paths, and
  the Rust, mypy, and pytest jobs pass with the code untouched.
- **SC-8**: A fresh session resumes from the repository files
  alone, completes a scoped change, and shows the
  verifications of the change.
- **SC-9**: The constitution text states the project root,
  the bootstrap rule, the root distinction, and the refresh
  prohibition, and carries version 2.1.0.
- **SC-10**: The unciae §25 amendment is merged (unciae
  master 59283c0, PR #235). No further amendment step is open
  in this cycle.

## Decisions

- D-1: The Spec Kit project root moves inside `.github`.
  The alternative of keeping the root layout costs nothing
  but misses the stated goal. The alternative of moving only
  `.specify` splits the feature numbering. The alternative
  of a symlink fights the `allow_symlinks: false` setting.
  The alternative of patching managed files is a fork at
  every upgrade.
- D-2: The two directories move together, in one commit,
  with `git mv` and no content change to managed files. A
  split move would leave a half-moved tree if the second
  half failed.
- D-3: The CLI stays at 1.2.2 in this cycle. An upgrade to
  1.5.0 changes the scaffolding and needs its own evaluation.
- D-4: The move follows the praeludium pilot (spec 014,
  ratified 2026-12-14) and the merged §25 amendment. No
  fleet rollout beyond limen rides in this cycle.
- D-5: The command files are not edited. Their `.specify`
  references stay valid as project-root-relative paths. The
  session discipline carries the difference, not a patch.

## Questions

- Q-1: Confirm that this specification, ADR 0004, and the
  constitution amendment to 2.1.0 are ratified together, and
  that the plan step starts only after that ratification.
- Q-2: Confirm that the CLI stays at 1.2.2 in this cycle and
  that v1.5.0 is a separate decision.
- Q-3: Confirm the bootstrap convention: absolute
  `SPECIFY_FEATURE_DIRECTORY` values when a session sets the
  variable by hand, project-root-relative values otherwise?
- Q-4: Confirm the constitution version bump to 2.1.0 for
  this amendment.

## Assumptions

- A-1: The owner ratifies this specification, ADR 0004, and
  the constitution amendment before the plan step starts.
- A-2: Spec Kit 1.2.2 and the `generic` integration stay in
  place for this cycle. No integration change rides along.
- A-3: The implementation touches no application code, no
  test, and no seed data. The Rust, mypy, and pytest jobs pass
  because the code is untouched.
- A-4: Limen has no `feature.json` today. The move neither
  fixes nor worsens anything about it. A `feature.json`
  created later stores a project-root-relative value (L6).
- A-5: The temporary test copy is evidence only. The
  implementation re-runs the script and CLI checks on the
  real branch; the investigation is not a substitute for the
  implementation verifications. The CLI checks in particular
  were not reproduced on this machine (L16) and must run at
  implementation.
