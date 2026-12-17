---
name: loom-playbook
description: loom's canonical conventions — the .docs/ layout, artifact templates, evaluation rubrics, status machine, commit convention, and gate definitions. Use when an agent or the orchestrator needs the standard template, rubric, or convention to apply to a managed project, or when aligning/initializing a project to loom's patterns.
---

# loom Playbook

The single source of conventions loom imposes on the projects it manages. The
orchestrator and the five role agents read from here; init applies it to a target
project. Improving how loom works = editing these files.

> loom does not copy this playbook into managed projects. It applies the *result*:
> a `.docs/` tree, a project `CLAUDE.md`, and concrete gate commands. This skill
> stays the source loom applies from.

## The `.docs/` layout (what loom creates in a managed project)

```
.docs/
├── research/      cited research notes (input to planning)
├── ADR/           numbered, immutable architecture decision records
├── spec/          durable, authoritative specs (frozen after approval)
├── slice-plans/   transient plans for in-flight slices (+ archive/)
├── evaluations/   <artifact-name>-eval.md blind verdicts
└── status/        roadmap.md · progress.md · handoff.md  (kept separate)
```

Durable (`spec/`, `ADR/`) changes only via planning. Transient (`slice-plans/`) is
archived on landing. On conflict, the spec wins.

## Templates (`templates/`)

| Artifact   | Template                | Authored by | Status flow |
|------------|-------------------------|-------------|-------------|
| Research   | `research.md`           | researcher  | Draft → Research Review → Approved |
| ADR        | `adr.md`                | planner     | Draft → Plan Review → Approved (for durable architectural decisions; then immutable) |
| Spec       | `spec.md`               | planner     | Draft → Plan Review → Approved (`<= 250` lines; frozen, amended in place via planning) |
| Slice-plan | `slice-plan.md`         | planner     | Draft → Plan Review → Approved → In Progress → Implemented → (code review) → Ready to Publish → Landed → Archived *(Light skips Plan Review & 3-finder local review on non-spec/non-ADR changes)* |
| Evaluation | `evaluation.md`         | evaluators  | (verdict file, not gated) |

### Spec & Slice Authoring Discipline

- **Clarify before drafting:** On new specs or major amendments, surface the 3–5 highest-leverage unresolved ambiguities to the owner (`Status: Needs Clarification`) before drafting full prose.
- **Tiered ADR authority:** Require an accepted ADR for durable architectural choices; routine feature specs may ground directly on an owner brief or approved research note.
- **Size & structure (`<= 250` lines):** Keep both specs and slice-plans single-purpose and `<= 250` lines (split larger capabilities), with concrete contracts, numbered mechanically testable `AC-*` acceptance criteria, and explicit failure modes.
- **In-place canonical revisions:** Revise specs and slice-plans in place and log a one-line delta in `## Revision Log` instead of appending round-by-round debate sections.

## References (`references/`)

- `status-machine.md` — statuses, transitions, and the dispatch table.
- `commit-convention.md` — **author-neutral** commit rules (no AI co-author, no
  role identity; blind review reads commits).
- `plan-eval-rubric.md` — what the plan evaluator checks.
- `code-eval-rubric.md` — what the code evaluator checks.
- `severity.md` — the shared BLOCKER/MAJOR/MINOR taxonomy and the PASS/FAIL rule
  both evaluators apply.
- `review-findings.md` — the format of the orchestrator-written, identity-neutral
  per-slice review-findings artifact (helper-assembled `loom-local-review/v1` output,
  ADR 0021) the blind code-evaluator reads; owns the artifact format, not the run or
  adjudication procedure.
- `docs-layout.md` — the `.docs/` layout loom scaffolds, with seed contents.
- `init-detection.md` — the single authoritative init-mode classifier (Greenfield / Unaligned / Initialized).
- `greenfield.md` — the Greenfield init behavior body (scaffold + seed + CLAUDE.md + gate).
- `unaligned.md` — the Unaligned init behavior body: **Unaligned-bare** (no pre-existing docs spine → reuse Greenfield scaffold + gate, then descriptive `spec/` back-fill) and **Unaligned-migrate** (pre-existing docs spine present → owner gate migrate/thin-pointer/abort + inline `migration-recipe.md` recipe).
- `migration-recipe.md` — the reusable Unaligned-migrate recipe (ADR 0009 §5/§7):
  ordered, idempotent cross-reference rewrite (specific-before-generic; negative
  lookbehind against self-match), the numbered-spine → `spec/` + `status/` split
  with two-directional link rewrite, the three reference forms, the
  living-rewritten vs archived-snapshot boundary, the operational preconditions
  (dirty-tree check, untracked-file handling, NUL-delimited lists), status
  preservation (per spec 06 §2b), and final link validation.
- `initialized.md` — the Initialized init behavior body (resume: state-derived menu mapped to the dispatch table → scope/gates + driver loop; idempotent playbook re-application).
- `gate-learning.md` — the unknown-stack gate-learning mechanism (inspect toolchain → propose `format → lint → test` → owner-confirm → run-green-once → record `gates/<stack>.md` + project `CLAUDE.md`; gate stays UNVERIFIED until it runs green once).
- `tooling.md` — **recommended** CLI/LSP toolkit by role, and the mechanical
  invariant-check discipline (verify with `rg -U`/`yq`/`ast-grep`/LSP, not by eye).
  All tools optional with graceful fallback.
- `parallelism.md` — worktree-per-slice parallelism (ADR 0008) **and the
  multi-session coordination layer** (ADR 0014/0015/0016): the
  create→work→land→cleanup workflow (with multi-session lock/claim/renewer layering),
  the `.docs/` coordination model (living docs + slice-plans index
  orchestrator-owned/main-only/serialized; slice branches carry only disjoint
  uniquely-named plan/eval/code), concurrency safety (git-CAS cross-session
  coordination via `refs/loom/lock` + `refs/loom/claims/<slice>`, lease-freshness
  liveness, `index.lock` backoff, crash cleanup, one-branch-per-slice), and the
  slicer-independence rule. The coordination CLI is the `loom-coord` executable
  (shipped at `plugins/loom/bin/loom-coord`, on `$PATH` when the plugin is enabled —
  invoke as the bare command `loom-coord`; subcommands: `session-start`, `lock-acquire`,
  `claim`, `lock-verify`, `lock-release`, `session-end`, and more — see the file's
  header for the full surface and exit codes).

## Gates (`gates/`)

The gate is `format → lint → test`, run in that order before a slice is
`Implemented`. **Verified gates ship for Rust (`gates/rust.md`), Shell
(`gates/shell.md`), Go (`gates/go.md`), Node / TypeScript (`gates/node.md`), and
Python (`gates/python.md`).** For an unknown stack, the full learn-a-gate path is
specified in `references/gate-learning.md` (inspect tooling → propose →
owner-confirm → run-green-once → record `gates/<stack>.md`). A gate stays
UNVERIFIED until it has run green once.

## Capability profiles & model tiers (ADR 0002, 0012, 0027, 0034)

- **Economy** (`researcher`) · **Standard** (`developer`, `orchestrator`) · **Deep review** (`planner`, `plan-evaluator`, `code-evaluator`).
- Exact per-client models and efforts are resolved via `loom-launch-role` and [`../../adapters/compatibility/v0.4.0.json`](../../adapters/compatibility/v0.4.0.json) (precedence: CLI > `.docs/loom-models.json` > ambient config > matrix fallback).

## Roles & Surfaces (ADR 0001, 0004, 0018)

The orchestrator (Claude `/loom:run`, Codex `$loom-run`, Antigravity `.agents/skills/loom-run`, or deterministic `plugins/loom/bin/loom run` CLI) spawns five cold role agents; they hand off through `.docs/` files and a commit per handoff. Evaluators review blind; no role approves its own work. Command surfaces: Claude `/loom:<name>` (`loom:<role>`), Codex `$loom-<name>`, Antigravity `.agents/skills/loom-<name>`.

## Workflow profiles & landing (ADR 0028)

Owner-selected workflow profiles (`loom-profile`): `light` (localized non-spec/non-ADR changes `<= ~150` LOC advisory; skips `plan-evaluator` and 3-finder `loom-review`), `standard` (default), and `strict` (adds advisory human pauses before developer dispatch and publication). Gate, cross-family cold code evaluation + gate rerun, author-neutral commits, and verified remote landing remain mandatory. `loom-land` defaults to single-commit squash publication (`--history squash`; `--history granular` optional).

## Thin orchestrator (ADR 0012)

The orchestrator runs on the **Standard** profile and stays thin: its context scales with the number
of in-flight artifacts, not the size of the work product. It passes roles `.docs/`
**paths, never bodies**; every role returns only a **bounded contract** (`Status:` +
path(s) + ≤~150-token summary + the one branch signal), never its body; the
orchestrator routes on the signal, not the prose; and it answers context pressure
with a **cold self-restart** from the status digest, not a lossy summary. See
[`references/orchestration.md`](references/orchestration.md) → *Context discipline*
and spec 04 → *Thin-orchestrator invariant*.
