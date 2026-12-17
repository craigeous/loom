# Project Instructions

Status: Living
Schema: loom-project-instructions/v1

## Read first

1. [Spec index](../spec/README.md)
2. [Session handoff](handoff.md)
3. [Progress](progress.md)
4. [Roadmap](roadmap.md)

## Core invariants

- Five cold lifecycle roles hand off through committed `.docs/` artifacts; no role
  evaluates its own work and only the root orchestrator delegates.
- Workflow profiles (`light` / `standard` / `strict`) tune ceremony (`light` skips
  plan evaluation and 3-finder review on non-spec/non-ADR diffs) while keeping the
  gate, cross-family cold evaluation with gate rerun, author-neutral commits, and
  verified remote landing mandatory (`loom-land` defaults to single-commit squash).
- Approved specs are frozen and changed only by a planner plus cold plan evaluator.
- The configured remote target and verified receipt establish `Landed`; local `main`
  is not publication authority and target refs are never force-pushed.
- Loom has a portable shared core with thin client/host adapters (`orca`/`hc` host
  authoring only with isolated POSIX evaluators; ADR 0036). A (platform, harness)
  pair is supported only in a release whose compatibility matrix lists it with
  complete conformance evidence; there is no private or partial support tier.
  Evidence from one platform or harness is not conformance for another.
- One canonical instruction digest renders Loom-owned blocks in root adapters.

## Gate

- Run `scripts/check` from any working directory; it performs the pinned metadata,
  format, lint, syntax, Bash runtime, link, and client-validation stages.
- The native Rust `loom` CLI owns all runtime commands, hooks, host orchestration
  (`loom host`, `loom run --host auto|direct|orca|hc`), and repository validation
  (`loom validate` / `scripts/validate-repository`), with thin Bash 3.2+ shims
  (`Git 2.34+`, `jq 1.6+`) and the optional pinned `scripts/check` toolchain.

## Repository map

- [`README.md`](../../README.md) — human installation, workflow profile, and CLI guide.
- [`plugins/loom/`](../../plugins/loom/) — distribution manifests, adapters,
  commands, roles, hooks, `bin/loom` (`doctor`, `host`, `run`, `decide`, `validate`,
  and all helpers), and playbook.
- [Specs](../spec/README.md) and [ADRs](../ADR/README.md) — intended design and
  immutable decision history.
- [Slice plans](../slice-plans/README.md) and [evaluations](../evaluations/README.md)
  — transient work and durable verdicts.
- [`scripts/check`](../../scripts/check) — reproducible repository gate.

## Reference index

- [Artifact lifecycle](../spec/03-artifact-lifecycle.md) — statuses, evaluation, and
  publication boundary.
- [Orchestrator](../spec/04-orchestrator.md) — routing, bootstrap, and recovery.
- [Command surface](../spec/07-command-surface.md) — client workflow/role mapping.
- [Playbook](../spec/08-playbook.md) — digest, hooks, helpers, and gate policy.
- [Packaging](../spec/10-packaging.md) — install behavior and release matrix.
