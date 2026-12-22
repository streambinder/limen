# Limen Constitution

**Status**: Ratified by the repository owner on 2026-12-07.

The canonical standard for this repository is the unciae golden standard
(`streambinder/unciae`, file `AGENTS.md`). This constitution restates the
rules of that standard that bind this repository, in the form that the
Spec Kit workflow checks. When a rule here and the canonical standard
disagree, the canonical standard wins and this document gets amended.

## Core Principles

### I. One Repository, One Deployable Unit

The repository builds one shim and one container image. The shim is a
Rust service with Python patches for the agent SDK. The root stays
minimal: a new root entry needs a justification. Configuration files
live in their conventional locations, never ad hoc.
(unciae §1, §2)

### II. CI Is the Source of Truth

A change is done when the continuous integration pipeline is green.
Local checks mirror the pipeline; local checks never replace the
pipeline. Do not push on red. (unciae §1, §17, §18)

### III. One Linting System

super-linter is the linter. Its configuration files live only under
`.github/linters/`. No linter configuration sits at the repository
root, not even as a symlink. Format code with the canonical formatter
of the language before every push: for Rust, `cargo fmt` and
`cargo clippy`; for Python, `ruff`; for Markdown, Prettier.
(unciae §3)

### IV. Tests and the Coverage Gate

Unit tests live next to the code that the tests cover, in the layout
that the toolchain dictates. Integration tests live separately. CI
runs the tests on every push. A failing test blocks the merge. CI
measures coverage on every push. Each Python project keeps line
coverage at or above 90%. Coverage below 90% blocks the merge.
Non-test code never changes to satisfy a test; the test changes
instead. (unciae §15)

### V. Minimal Owned Surface

The repository owns its product logic and nothing else. For every other
functionality, first simplify the problem away, then delegate to a
specialized library with an established reputation. Pin exact
dependency versions where possible. (unciae §16, §16.1)

### VI. Commits and Pull Requests

Commits follow Conventional Commits: one logical change per commit,
signed, with no artificial-intelligence attribution trailers. Commit
messages and pull request descriptions never name a verification
subject; describe the class of the subject and the outcome instead.
The owner merges. (unciae §7, §19, §24)

### VII. Containers and Releases

Build for linux/arm64 only. Pin every action and base image. Publish
never runs on a pull request. (unciae §5, §10, §11)

### VIII. Writing and Consistency

Technical writing follows ASD-STE100: short sentences, one term for
one concept, active voice. A change follows the conventions of the
file that the change touches. Do not reformat parts that the change
does not touch. (unciae §22, §23)

## Project Constraints

These constraints are decisions of the repository owner for this
project. Each constraint stands until the owner replaces it with a
recorded decision.

### Credentials

API keys arrive only through the environment, never in code, docs,
fixtures, or commit messages. The shim compares a presented key
against the configured keys in constant time. A missing or wrong key
gets a 403 with `invalid_api_key`. Rotate a key by changing the
environment and restarting the container. No key is ever logged.

### Logs

Logs never carry message contents. Logs carry only lengths, timings,
and event types. A log line that would expose a prompt, a reply, or
a key is a defect.

### One Agent per Shim

One shim serves one agent instance. Model aliases name that
instance. Session aliases name the conversations of that instance.
A second agent instance needs its own shim.

### Pull Only

The model acts only inside a turn that the local agent started. The
shim never initiates work on its own. The shim holds no conversation
content state: each turn carries only the new tail of the
conversation, and the backend session holds the transcript. Two
bounded exceptions exist. The Responses routing map (decision 0009):
shim-issued conversation and response IDs map to one live session,
bounded by a per-token cap and an idle TTL, with explicit delete and
closure through the background queue and the orphan sweep. The map
holds IDs, the bound model, a token hash, metadata, timestamps, and
initial items held until the first bound response. It holds no
transcript. The Videos job store (decision 0010): one record per
async video job holds the request fields, the job state, and the
finished bytes between create and download, bounded by active,
record, and byte caps and a retention expiry, with explicit delete.
The generation session is deleted after the harvest; the store holds
no transcript.

### Dual Credentials

The shim accepts a gadget credential, a web credential, or
both. For each operation the shim uses the credential that
applies best to that operation. Operations route through a
generic client over a web adapter and a gadget adapter.
Each operation declares its adapters in order of power for
that operation. The client degrades to the weaker adapter
and fails only when every configured adapter fails.
Operations outside the gadget scope use the web
credential when the operator configures one. When a credential
is absent, only the operations that need it degrade. Every
other operation keeps working. This constraint replaces the
former "No Web Credentials" rule; the replacement is recorded
in decision 0003. Decision 0006 records the generic-client
amendment.

### Specification Cycle

Every bounded change follows the Spec Kit cycle: specification,
clarification, plan, tasks, analysis, implementation, convergence.
The specification describes the next change, never the whole system
retroactively. Completed feature directories stay as immutable
historical records. A significant decision goes to the decision
register under `.github/.specify/memory/decisions/`, in MADR format, one file
per decision. An accepted decision is reused; a replaced decision
stays in the register and names its successor.

The Spec Kit project root is `.github/`: the decision register
lives in `.github/.specify/memory/decisions/`, the constitution
in `.github/.specify/memory/constitution.md`, and the feature
artifacts in `.github/specs/NNN-<short-name>/`. The repository
root is the code root, not the Spec Kit root. The agent
bootstraps a session from inside `.github/` or with
`SPECIFY_INIT_DIR=.github`; it runs the scripts as
`.github/.specify/scripts/bash/...` from the repository root;
`SPECIFY_FEATURE_DIRECTORY` takes a project-root-relative value
such as `specs/003-x`, or an absolute path, never a
repository-root-relative value. The scripts return `.github` as
`REPO_ROOT`; the code, the tests, and the Git operations use
the repository root, so no `cargo` or Git command runs with
`.github` as its working directory on the strength of
`REPO_ROOT` alone. A scaffolding refresh runs only from inside
`.github/`: `specify init --here` from the repository root is
prohibited, because it recreates a blank root `.specify/`.

## Working Agreements

This section restates the operative form of the principles, so the
repository stays self-contained for the points that the golden
standard states in full. A new session applies these agreements
without further sources.

### Branches and commits

- A feature branch carries the name `feat/<short-name>`.
- A commit follows Conventional Commits. The subject holds at most
  72 characters, uses the imperative, carries no terminal period,
  and contains none of the characters `()[]"'`/,:;`.
- A commit body holds one sentence of at most 100 characters and
  ends with a period. The body states why, not what.
- One logical change makes one commit.
- A pull request holds one commit or more. One commit stays
  the preference.
- Each file a pull request changes appears in exactly one
  commit of the pull request.
- A specification pull request holds one commit.
- An implementation pull request holds one commit per plan
  phase. A small change holds one commit.
- A fix for a red feature branch amends the failing commit. The
  push uses force with an explicit lease that names the remote
  commit. Nobody amends or force-pushes the default branch.

### Text and formatting

- Prettier formats every authored Markdown file. The author runs
  prettier, in the major version the lint image bundles, on each
  authored file before the push.
- Codespell checks every text file in CI. Authored text passes
  codespell before the push.

## Governance

The owner ratifies this constitution and every amendment. The agent
drafts amendments and records the ratified text. Every pull request
review checks compliance with this constitution. A rule that proves
wrong is amended through a recorded decision; the rule is never
silently ignored.

**Version**: 2.4.0 | **Ratified**: 2026-12-07 | **Last Amended**: 2026-12-22
