# 0035 — Native Rust CLI, Tiered Workflow Profiles, and Modernized Spec Authoring

Status: Accepted
Date: 2026-12-16

## Context

Loom's original runtime implemented its driver and helpers in POSIX/Bash 3.2 scripts plus a Node.js `loom run` engine under [ADR 0018](0018-shared-core-and-client-adapters.md) and [ADR 0019](0019-supported-runtime-and-release-contract.md), while leaving workflow-profile differentiation and landing history open pending benchmark evidence in the [repository improvement plan](../repository-improvement-plan.md).

Operational experience and paired benchmarks showed three friction points:
1. Heavy ceremony on small bugfixes (full plan evaluation and 3-finder local review on every tiny fix) drove contributors to bypass the loop.
2. Maintaining thousands of lines of Bash 3.2 JSON/git orchestration and split Node.js logic slowed changes and increased quoting/version-pin fragility.
3. Spec templates lacked concrete contracts, numbered acceptance criteria, failure modes, and a pre-draft clarification step, producing avoidable evaluation churn.

Following [ADR 0028](0028-landing-history-policy.md) (default single-commit squash landing) and [ADR 0034](0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md) (five-harness v0.3.0 scope), Phase 1 introduced the native Rust `loom` crate (`Cargo.toml` / `src/`) installed to `~/.local/bin/loom` and retired `loom-run.mjs`.

## Decision

1. **Native Rust CLI behind thin Bash 3.2 shims (partially supersedes ADR 0019 §1 Bash-only runtime):**
   - Core Loom subcommands, helpers, PreToolUse/PreCompact hooks, and repository validation migrate incrementally into one compiled Rust binary (`Cargo.toml` / `src/`, installed via `cargo install --path . --root ~/.local --force`). No compiled binaries are committed to git.
   - Entry points under `plugins/loom/bin/` and `plugins/loom/hooks/` remain thin Bash 3.2+ shims delegating to the native `loom` binary so plugin manifests, hook wiring, and client adapters stay unchanged while retiring Node.js from `loom run` and eliminating fragile Bash 3.2 JSON/state code.

2. **Risk-tiered workflow profiles and single-commit squash landing (extends ADR 0028):**
   - Promotes `light` / `standard` / `strict` workflow profiles (`loom-profile`) and default single-commit squash publication (`loom-land --history squash`; `--history granular` opt-in) into frozen design.
   - `light` (localized non-spec/non-ADR changes `<= ~150` LOC advisory) skips `plan-evaluator` and the 3-finder local review (`loom-review`), recording `skipped: profile-light`. `standard` is the default full workflow. `strict` adds advisory human pauses before developer dispatch and publication.
   - Mandatory across all profiles: the full mechanical gate, independent cold cross-family code evaluation + gate rerun, author-neutral identity, and verified remote landing. `.docs/spec/` and `.docs/ADR/` remain disallowed under `light`.

3. **Modernized spec-building playbook:**
   - Specs target `<= 250` lines (split by subsystem/capability when larger), declare concrete `## Contracts & Interfaces`, numbered mechanically testable `## Invariants & Acceptance Criteria` (`AC-1`, `AC-2`, ...), `## Edge Cases & Failure Modes`, and `## Out of Scope & Non-Goals`, clarify key ambiguities before drafting (`Status: Needs Clarification`), and evolve via focused in-place amendments recorded in `## Revision Log`.
   - Managed projects apply tiered authority: ADRs are required for durable architectural/cross-cutting decisions, while routine feature specs may ground directly on an owner brief or approved research note.

## Consequences

- `loom` achieves deterministic Rust execution with zero Node.js runtime dependency in `loom run` and keeps client plugin catalogs, thin skill/command/agent routes, and `hooks.json` intact behind tiny Bash 3.2 shims.
- Daily bugfix and feature iteration avoids unnecessary plan-eval / 3-finder ceremony under `light` without weakening gate or cross-family evaluation guarantees.
- Spec ambiguity and review churn drop via upfront clarification and testable `AC-*` mappings across specs, slice-plans, and code evaluations.
- Follow-on slices complete the phased Rust migration of hooks, standalone helpers (`loom-land`, `loom-launch-role`, `loom-coord`, `loom-review`, `loom-eval-workspace`, `loom-decide`), and repository validation (`validate-repository.mjs`).
