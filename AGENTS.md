# AGENTS.md — loom (Codex CLI Adapter)

Entry point for OpenAI Codex agents working in or running Loom from `/Users/craig/git/loom`.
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
- Codex workflows use `$loom-<name>` and installed helpers resolve from the physical
  Codex skill-source ascent; see specs 03, 04, 07, 08, and 10 for authority.
<!-- loom:project-instructions end -->

## Read first

1. `.docs/spec/README.md` — reading order and non-negotiable architectural invariants.
2. `.docs/status/handoff.md` and `.docs/status/progress.md` — live state and recent work.
3. `README.md` — human install, `light`/`standard`/`strict` profiles, and CLI usage.

## How loom works in Codex

- **Workflows (`$loom-*`):** `$loom-init` (setup/align), `$loom-run [scope]` (orchestrator loop), `$loom-doctor`, `$loom-status`, and one-off role passes (`$loom-research`, `$loom-plan`, `$loom-eval-plan`, `$loom-develop`, `$loom-eval-code`). Role subagent skills live at `plugins/loom/skills/loom-*/SKILL.md`.
- **Profiles & landing:** Choose `light` (skips plan-eval and 3-finder `loom-review` on non-spec/non-ADR changes), `standard` (default), or `strict` (adds advisory human pauses). Every profile enforces gate, cross-family cold evaluation + gate rerun, and verified landing (`loom-land` defaults to `--history squash` for a single clean author-neutral commit).
- **Deterministic CLI:** `plugins/loom/bin/loom` (shim to the native Rust `loom` binary at `~/.local/bin/loom`) exposes `loom doctor`, `loom host <detect|status>`, `loom run` (state machine persisted in `.git/loom/run.json` with `--host auto|direct|orca|hc`; dry-run unless `--execute`), `loom validate` (and `scripts/validate-repository` shim), `loom profile`, `loom verify-identity`, `loom resolve-helper`, and `loom decide` (optional SystemOne/Jev helper, off by default unless `LOOM_SYSTEMONE_ENABLED=1` or `--require`).
- **Hooks:** PreToolUse guards enforce author-neutral commits (`git-identity-guard.sh`, scoped outside Loom sessions/repos) and role boundaries (`role-governance-guard.sh`). Codex exports both `PLUGIN_ROOT` and `CLAUDE_PLUGIN_ROOT` for compatibility; identical physical roots resolve cleanly as `codex`. If hook contents change, re-approve via `/hooks` in Codex CLI.

## Helper & role resolution (never guess `$PATH` or env vars)

1. Resolve allowlisted helpers (`loom-coord`, `loom-verify-identity`, `loom-review`, `loom-eval-workspace`, `loom-doctor`, `loom-profile`) by ascending two directories (`../..`) from your loaded `skills/<skill>/SKILL.md` path:
   ```sh
   loom-resolve-helper codex "<abs-path-to-skills>/<skill>/SKILL.md" <helper>
   ```
2. Launch cold roles strictly through `plugins/loom/bin/loom-launch-role codex <role>` (or `auto <evaluator-role> --routing-file <abs-path>`), which validates [`plugins/loom/adapters/compatibility/v0.4.0.json`](plugins/loom/adapters/compatibility/v0.4.0.json) and enforces one-level isolation + cross-family evaluation.

## Repository map & gates

- [`plugins/loom/`](plugins/loom/) — canonical roles (`roles/`), shared skills (`skills/`), finders (`finders/`), CLI/helpers (`bin/`), hooks (`hooks/`), schemas (`schemas/`), and playbook (`skills/loom-playbook/`).
- [`.docs/`](.docs/) — design memory (`spec/`, `ADR/`, `research/`, `slice-plans/`, `evaluations/`, `status/`). Specs change only via planning; ADRs are immutable.
- **Gates (`plugins/loom/skills/loom-playbook/gates/`):** Verified gates ship for Rust (`rust.md`), Shell (`shell.md`), Go (`go.md`), Node / TypeScript (`node.md`), and Python (`python.md`). Iterate on touched shell files with `shfmt -i 4 -d -ln bash`, `shellcheck -s bash`, `bash -n`, and `TMPDIR=/private/tmp bats ... </dev/null`, then run `TMPDIR=/private/tmp LOOM_BATS_JOBS=4 scripts/check </dev/null` on candidate commits.
