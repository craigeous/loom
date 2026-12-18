# CLAUDE.md — loom

loom is a multi-client plugin (Claude Code, Codex CLI, Antigravity) that automates a
spec-driven development loop with five cold-evaluated roles. This file is the entry point for any agent working in this repo.
<!-- loom:project-instructions begin schema=loom-project-instructions/v1 sha256=26a0e568f981d265efd19ec2aa4e9d17a8a1e990210a93a261476580655d17ee -->
## Loom project instructions

- Read `.docs/spec/README.md`, `.docs/status/handoff.md`, progress, then roadmap.
- Five cold roles use committed artifacts; no self-review; only root delegates.
- Workflow profiles (`light` / `standard` / `strict`) tune ceremony while keeping gate,
  cross-family cold evaluation + gate rerun, author-neutral commits, and verified remote
  landing mandatory (`loom-land` defaults to single-commit squash).
- Specs change only through planner + cold plan evaluation. Remote verification and
  receipt establish `Landed`; never force-push a target.
- Keep shared policy portable and client adapters thin (`orca`/`hc` authoring-only
  hosts with isolated POSIX evaluators; ADR 0036). A (platform, harness) pair is
  supported only in a release whose compatibility matrix lists it with complete
  conformance evidence; there is no private or partial support tier. Evidence from
  one platform or harness is not conformance for another.
- Run `scripts/check`; native Rust `loom` owns runtime commands (`doctor`, `host`, `run`),
  hooks, and repository validation (`loom validate` / `scripts/validate-repository`),
  with thin Bash 3.2+ shims (`Git 2.34+`, `jq 1.6+`).
- Claude workflows use `/loom:<name>` and installed helpers resolve from the physical
  Claude plugin root; see specs 03, 04, 07, 08, and 10 for authority.
<!-- loom:project-instructions end -->

## Read first

1. `.docs/spec/README.md` — reading order and non-negotiable decisions.
2. `.docs/status/handoff.md` and `.docs/status/progress.md` — current state and next step.
3. `README.md` — human install, `light`/`standard`/`strict` profiles, and CLI guide.

## What loom is (one paragraph)

loom is a multi-client plugin (Claude Code, Codex CLI, Antigravity; see `README.md` and spec 10). The orchestrator is the main `/loom:run` session (or the deterministic `plugins/loom/bin/loom run` CLI); it selects a workflow profile (`light` skips plan-eval and 3-finder review on non-spec/non-ADR changes; `standard` default; `strict` adds advisory pauses) and spawns five cold roles (`researcher`, `planner`, `plan-evaluator`, `developer`, `code-evaluator`) that hand off through committed `.docs/` files. Evaluators review blind from sanitized snapshots and never approve their own family's work. Slices squash-land cleanly by default via `loom-land`. Specs are frozen after approval and change only via planning.

## Map (where authoritative things live)

- **`plugins/loom/`** — commands/agents (thin Claude adapters), `roles/*.md` (canonical role contracts), `skills/loom-*` (shared workflow bodies), hooks, and Claude/Codex manifests (`.claude-plugin/marketplace.json`, `.agents/plugins/marketplace.json`).
- **`plugins/loom/adapters/`** — versioned compatibility matrices (`v0.2.0`, `v0.3.0`, `v0.4.0`, `v0.4.1`), installed-root/host bindings, and release fixtures.
- **`.docs/`** — loom's own design memory (`spec/`, `ADR/`, `status/`, `slice-plans/`, `evaluations/`); not a plugin component.
- **`plugins/loom/hooks/`** — `git-identity-guard.sh`, `role-governance-guard.sh`, and `precompact-write-ahead-backstop.sh`; shared `hooks.json` with policy/wire split across clients.
- **`src/` & `plugins/loom/bin/`** — Rust `loom` crate (`doctor`, `host`, `run`, `decide`, `validate`, `profile`, `verify-identity`, `resolve-helper`, `hook`, `land`, `launch-role`, `host-hc`, `host-orca`, `coord`, `review`, `eval-workspace`) installed at `~/.local/bin/loom` with thin Bash 3.2+ shims in `plugins/loom/bin/`, `plugins/loom/hooks/`, and `scripts/validate-repository`.
- **`gates/*.md`** — verified gates (`rust.md`, `shell.md`, `go.md`, `node.md`, `python.md`); unknown stacks follow `references/gate-learning.md`.
- **`references/`** — `init-detection.md`, `greenfield.md`, `unaligned.md`, `initialized.md`, `status-machine.md`, `tooling.md`, `parallelism.md`, `review-findings.md`, `orchestration.md`, `commit-convention.md`, `severity.md`.

## Gate & Update Discipline

The gate is **format → lint → test**: Rust (`cargo fmt --check` → `cargo clippy --locked --all-targets -- -D warnings` → `cargo test --locked`) and Shell (`shfmt -i 4 -d -ln bash` → `shellcheck -s bash` → `bash -n`). Iterate with targeted checks + `TMPDIR=/private/tmp` on macOS, then run full `TMPDIR=/private/tmp scripts/check </dev/null` on the candidate commit. Keep this curated digest `<= 100` lines (spec 08); update `.docs/status/project-instructions.md` and derived adapters together when durable conventions change, leaving per-slice history in `.docs/status/progress.md`.
