# CLAUDE.md — loom

loom is a multi-client plugin (Claude Code, Codex CLI, Antigravity) that automates a
spec-driven development loop with five cold-evaluated roles. This file is the entry point for any agent working in
this repo.
<!-- loom:project-instructions begin schema=loom-project-instructions/v1 sha256=1c04cef53e48e9ca8830087536edc77948f71b176de0e02393defaddb495ee11 -->
## Loom project instructions

- Read `.docs/spec/README.md`, `.docs/status/handoff.md`, progress, then roadmap.
- Five cold roles use committed artifacts; no self-review; only root delegates.
- Specs change only through planner + cold plan evaluation. Remote verification and
  receipt establish `Landed`; never force-push a target.
- Keep shared policy portable and client adapters thin. A (platform, harness)
  pair is supported only in a release whose compatibility matrix lists it with
  complete conformance evidence; there is no private or partial support tier. Evidence
  from one platform or harness is not conformance for another.
- Run `scripts/check`; runtime floors are Bash 3.2+, Git 2.34+, and jq 1.6+.
- Claude workflows use `/loom:<name>` and installed helpers resolve from the physical
  Claude plugin root; see specs 03, 04, 07, 08, and 10 for authority.
<!-- loom:project-instructions end -->

## Read first

1. `.docs/spec/README.md` — reading order and non-negotiable decisions.
2. The specific spec for the area you are changing.
3. `.docs/status/handoff.md` — restart instructions and current next step.
4. `.docs/status/progress.md` — status source of truth.

## What loom is (one paragraph)

loom is a multi-client **plugin** (Claude Code, Codex CLI, Antigravity; see README.md and spec 10). The **orchestrator is the main session running
the `/loom:run` command**; it spawns five cold role agents — researcher, planner, plan
evaluator, developer, code evaluator — each on a chosen model **tier** (sub-agents
can't spawn sub-agents, so only the orchestrator spawns). Roles never share live
context; they hand off through files in `.docs/`, and **every handoff commits**.
An artifact's **status** is the dispatcher. Evaluators review work **blind** (no
author identity, no author reasoning, diffing commits), and no role ever reviews
work it produced — role separation guarantees no self-approval. Specs are frozen
after approval and change only via planning. Design decisions are in
`.docs/spec/` and `.docs/ADR/`.

## Map (where authoritative things live)

- **`plugins/loom/`** — commands/agents (thin Claude adapters), `roles/*.md` (canonical role contracts), `skills/loom-*` (shared client-neutral workflow bodies), hooks, and separate Claude/Codex manifests; catalogs are `.claude-plugin/marketplace.json` and `.agents/plugins/marketplace.json`.
- **`plugins/loom/adapters/`** — versioned compatibility matrices (v0.2.0, v0.3.0), installed-root/host bindings, and release metadata fixtures.
- **`.docs/`** — loom's own design memory (dogfooding); not a plugin component.
- **`plugins/loom/hooks/`** — `git-identity-guard.sh` (ADR 0003), `role-governance-guard.sh`, and `precompact-write-ahead-backstop.sh` (ADR 0013 §Decision 5); one shared `hooks.json` for both clients (policy/wire split at the executable boundary, spec 08; 12-case (2 clients × 2 events × 3 outcomes; 48 fixture files at 4/case) `hooks/fixtures/hook-wire-v1/` product); shell-gated.
- **`plugins/loom/bin/`** — `loom` (`doctor`, `run`, `decide` CLI entry point), `loom-run.mjs` (deterministic state-machine driver), `loom-doctor` (foundation diagnostics), `loom-coord` (multi-session coordination CLI; ADR 0014/0015/0016), `loom-land` (remote landing helper; ADR 0020/0028), `loom-review` (local 3-finder review runner; ADR 0021), `loom-eval-workspace` (sanitized workspace and gate runner; ADR 0022), `loom-resolve-helper` (installed-root helper resolution), `loom-launch-role` (sole client role launcher, compatibility-matrix-driven), `loom-verify-identity` (post-commit identity check), `loom-profile` (workflow profile resolver), `loom-decide` (optional SystemOne/Jev decision helper), `loom-host-hc` (observation and cleanup helper for `hc`, launch unsupported), `loom-host-orca` (observation and cleanup helper for `orca`, launch unsupported); on `$PATH`.
- **`gates/rust.md`** — Rust gate loom imposes on managed projects.
- **`references/init-detection.md`** — Greenfield/Unaligned/Initialized classifier; all `/loom:*` run this first (M2).
- **`references/greenfield.md`** — Greenfield init body (scaffold + seed + CLAUDE.md + gate).
- **`references/unaligned.md`** — Unaligned init body: bare (back-fill) + migrate (owner gate) (ADR 0009).
- **`references/initialized.md`** — Initialized init body (resume: state-derived menu → driver loop; idempotent re-apply).
- **`references/gate-learning.md`** — unknown-stack gate learning (inspect → propose → confirm → green-once → record).
- **`references/tooling.md`** — recommended CLI/LSP toolkit + verify-mechanically-not-by-eye discipline.
- **`references/parallelism.md`** — worktree-per-slice ops + multi-session coordination (ADR 0008, 0014/0015/0016).
- **`references/migration-recipe.md`** — reusable Unaligned-migrate recipe (ADR 0009 §5/§7).
- **`references/review-findings.md`** — review-findings artifact + Loom-owned local 3-finder review protocol at `Implemented` (ADR 0021).
- **`references/orchestration.md`** — context discipline + cold restart + ~60% trigger + bounded return (ADR 0012, 0013); infra-blocked escalation + degraded-review honesty + incremental-commit (ADR 0017).

When editing the playbook/agents, keep them consistent with `.docs/spec/` + ADRs.

## Project conventions

- Durable memory is `.docs/spec/` and `.docs/ADR/`. Specs win over plans on
  conflict. ADRs are immutable after acceptance (supersede, never rewrite).
- Transient working memory is `.docs/slice-plans/`. Plans propose; specs decide.
- Evaluation verdicts live in `.docs/evaluations/<artifact-name>-eval.md`.
- The three living docs in `.docs/status/` (roadmap, progress, handoff) are kept
  separate, each with one job.

## Gate

The standard loom gate is **format → lint → test**, run in that order before any
slice is considered `Implemented`. Verified gates ship in
`plugins/loom/skills/loom-playbook/gates/`.

**Rust gate** (`gates/rust.md`):
`cargo fmt --check` → `cargo clippy --all-targets -- -D warnings` → `cargo test`

**Shell gate** (`gates/shell.md`) — Bash 3.2+ with pinned format, lint, syntax,
runtime, metadata, link, and client-validation stages. During iteration, run targeted
checks (`shfmt -i 4 -d`, `shellcheck -s bash`, `bats --filter <pattern> <file>` with
`TMPDIR=/private/tmp` on macOS); run the full repository gate once on the candidate
commit (`TMPDIR=/private/tmp LOOM_BATS_JOBS=4 scripts/check`).

For other stacks, the unknown-stack path is specified in
`plugins/loom/skills/loom-playbook/references/gate-learning.md` (inspect toolchain
→ propose `format → lint → test` → owner-confirm → run-green-once → record
`gates/<stack>.md` + project `CLAUDE.md`; a gate stays UNVERIFIED until it has run
green at least once). loom imposes this gate on managed projects and on itself.

## Update this file before committing

This file is a **curated digest**, not a changelog. The **developer's finalize pass**
updates it only when a landed slice changes a durable convention, layout fact, or gate
(spec 03 step 2; boundary in `.docs/spec/08-playbook.md`, *Evolving the playbook*).
Per-slice history stays in `.docs/status/progress.md`. On conflict, the specs win.
Keep this file ≤ ~100 lines (spec 08, *§ Shape and Concision Discipline*); point, don't restate.
