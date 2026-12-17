# Session Handoff

Status: Living

Restart instructions and compact current context. `progress.md` is the status
source of truth; `roadmap.md` is milestone order.

Current milestone: M10

## Start here each session

1. Confirm repo:
   ```sh
   cd /Users/craig/git/loom
   git status --short
   ```
2. Read `.docs/spec/README.md`, then `.docs/status/progress.md` and this file.
3. Commits are author-neutral under one uniform git identity; roles must not set or
   override `user.*`. Client workflows run via `/loom:*` (Claude), `$loom-*` (Codex),
   or `.agents/skills/loom-*` (Antigravity); deterministic CLI entry point is
   `plugins/loom/bin/loom` (`doctor`, `run`, `decide`).

## Where things stand
- **Landed (`2026-12-16`) — Tier 3 Orca & Herdr (`hc`) Host Awareness (ADR 0036):** Added `src/host.rs` (`loom host detect|status` with `ORCA_CLI_COMMAND` & floor checks `orca >= 1.4.250` / `hc >= 0.1.16` without exposing secrets), enabled authoring-only launching (`"launch": "authoring-only"`) + `worktree-*`/`read`/`label` verbs in `loom host-orca` and `loom host-hc` (failing closed on evaluators), added symmetric `orca` deny policy in `src/hooks.rs`, added in-process cross-family launch resolution in `src/launch_role.rs`, wired `--host auto|direct|orca|hc`, `--worktree`, UI status comments, and built-in runners into `loom run --execute` while keeping evaluators in env-scrubbed isolated POSIX processes, and updated schemas/fixtures/Bats/docs.
- **Landed (`49f42cf`, `c6b20ad`, 2026-12-16) — Rust Migration Phase 4:** Ported `loom-decide` (`src/decide.rs`) and `validate-repository.mjs` (`src/validate/`) into native Rust (`loom validate` / `scripts/validate-repository`) with zero Node.js runtime dependency; completed all 4 Rust migration phases (`doctor`, `host`, `run`, `profile`, `verify-identity`, `resolve-helper`, `coord`, `land`, `review`, `eval-workspace`, `launch-role`, `hook`, `host-hc`, `host-orca`, `decide`, `validate`).
- **Completed (2026-12-16) — Human & agent docs overhaul:** Refreshed `README.md` (macOS install/`$PATH`/Codex/Claude/Antigravity usage, `light`/`standard`/`strict` profiles, squash landing, fixed `loom` vs `loom-*` helper commands, `loom run`/`loom decide`), synchronized `.docs/status/project-instructions.md` and `CLAUDE.md`/`AGENTS.md`/`GEMINI.md`, synced playbook/skills/gates, and updated `.docs/status/*`.
- **Landed (`ba0bd1c`, 2026-12-16):** Deterministic `loom run` Node.js driver CLI (`plugins/loom/bin/loom-run.mjs` + `.git/loom/run.json` resume state, `loom` dispatch for `doctor`/`run`/`decide`, opt-in `loom-decide` wiring, 13 Bats tests in `loom-run.bats`).
- **Landed (`69833a4`, 2026-12-16):** Differentiated workflow profiles in `loom-profile` (`policy`, `resolve --with-policy`, `check-light`), `loom-eval-workspace --profile-light`, and playbook docs (`light` skips `plan-evaluator` and 3-finder `loom-review` on non-spec/non-ADR changes).
- **Landed (`9f2cf16`, 2026-12-16):** ADR 0028 single-commit `--history squash` default and read-only `--verify-integrated` cleanup proof in `loom-land` (preserving `--history granular`).
- **Landed (`383b989`, `5ab1ca8`, `3bb2a3c`, 2026-12-16):** SemVer validation in hooks and `loom-resolve-helper`, Codex identical-root shim selection, non-Loom hook scoping, stale v0.2 doc alignment, and Bats PTY hang fix (`rm -f` + `</dev/null`).
- **Published (2026-11-08):** `v0.3.0` release tag and release evidence (`.docs/evaluations/release-evidence/v0.3.0.json`, ADR 0032 E1–E5, ADR 0034) committed to `main`. Live conformance proven across all five admitted harnesses on macOS 14+ Apple silicon: Claude Code CLI (2.1.216 floor), Codex CLI (0.144.6 floor), Antigravity CLI (1.4.12 floor), Orca host (1.4.250 floor), and Herdr (`hc`) host (0.1.16 floor).
- **Landed (2026-11-08):** `v0.3.0-live-proof` (M9 / v0.3.0 Slice 5): release conformance, schema amendment to `loom-release-evidence-v1` (5-pair requirement for v0.3.0, mandatory `evaluatorDelegation` for host harnesses), repository validator `--release` option and multi-release chain validation, product version bump to 0.3.0 across manifests, toolchain contracts, and launcher default release, CHANGELOG `## [0.3.0]`, v0.3.0 metadata fixtures; all 113 tests in `loom-launch-role.bats` and 268 tests in `repository-validation.bats` passing; local review `ran-clean`; code evaluation passed Round 0 (PASS via OpenAI Codex `gpt-6.1-terra`); plan archived.
- **Landed (2026-11-08):** `antigravity-model-adapter` (M9 / v0.3.0 Slice 4): Antigravity model adapter (`plugins/loom/bin/loom-launch-role` model-family extraction across anthropic, openai, google, and oss; cross-family evaluation invariant enforcement with fail-closed checks on aliases and missing author models; author routing persistence via `--routing-file`; Antigravity CLI floor 1.4.12 enforcement), `plugins/loom/adapters/roots/antigravity-plugin-root-v1.json` registered under `loom-installed-root-binding-v1.schema.json`, `v0.3.0.json` matrix `clientFloors.antigravity` registered with `1.4.12` floor, profile mappings, root descriptor, byte-equal fixture, and repository validator checks; 113/113 Bats tests in `loom-launch-role.bats` passing; local review `ran-clean`; code evaluation passed Round 0 (PASS via OpenAI Codex `gpt-6.1-terra`); plan archived.
- **Landed (2026-11-08):** `orca-host-adapter` (M9 / v0.3.0 Slice 3): `loom-host-orca` observation/cleanup helper, `v0.3.0` matrix `hostFloors.orca` registration, `loom-host-binding-v1` schema update, fixture, and repository validator; 22/22 Bats tests passing under Bash 3.2; local review `ran-clean`; code evaluation passed Round 2 (PASS via OpenAI Codex `gpt-6.1-terra`); plan archived.
- **Landed (2026-11-08):** `hc-live-probe` (M9 / v0.3.0 Slice 2): generic live probe script `scripts/hc-live-probe` and offline Bats suite `scripts/tests/hc-live-probe.bats` (20/20 tests passing under Bash 3.2, 260 LOC budget respected); local review `ran-clean`; code evaluation passed Round 5 (PASS via OpenAI Codex `gpt-6.1-terra`); live probe executed with scratch evidence recorded; plan archived.
- **Landed (2026-11-08):** `hc-host-adapter` (M9 / v0.3.0 Slice 1): `loom-host-hc` observation/cleanup helper, `v0.3.0` matrix `hostFloors` registration, `loom-host-binding-v1` schema, fixture, and repository validator; 271 Bats tests passing; code evaluation passed Round 4 (PASS via OpenAI Codex `gpt-6.1-terra`); plan archived.
- **Accepted (2026-11-08):** ADR 0034 (Admit Antigravity, Orca, and Herdr (`hc`) to v0.3.0 Scope and Settle Evaluator Governance) Accepted after Round 3 PASS via Codex cross-family evaluation. Formally admits Antigravity, Orca, and Herdr to v0.3.0. Settles host evaluator governance (ADR 0034 §2): interactive roles run inside host harnesses (`herdr`, `orca`), while evaluators run in cold, isolated POSIX workspaces with certified model CLIs (`codex` or `claude`). Slices ordered: (1) `hc-host-adapter`, (2) `hc-live-probe`, (3) `orca-host-adapter`, (4) `antigravity-model-adapter`.
- **Landed (2026-11-07):** `codex-launch-schema-fix` (v0.2.1 preparation): removed `--output-schema` from `codex exec` in `loom-launch-role`, allowing native unwrapped execution; enforced non-symlinked regular file check on launch descriptor schema; 103/103 Bats tests passing.
- **Published (2026-11-07):** `v0.2.0` release tag and release evidence (`.docs/evaluations/release-evidence/v0.2.0.json`, ADR 0032 E1–E5, ADR 0033 D3) published to `origin/main`. Live conformance proven for Claude Code CLI (2.1.216 floor) and Codex CLI (0.144.6 floor) on macOS 14+ Apple silicon.
- **Landed (2026-11-07):** `release-conformance-and-evidence-schema` via remote-direct: v0.2.0 release-evidence schema (`loom-release-evidence/v1`) and chain validator, macOS-only CI runner and docs alignment (G4, G5; ADR 0032 §3, §8).
- **Landed (2026-11-06):** `launcher-matrix-and-rotation-fix` via remote-direct: `loom-launch-role` binds the release compatibility matrix (0.2.0 default) and rotates the default to two clients (claude ↔ codex), without Antigravity.
- **Landed (2026-11-06):** `instruction-adapter-sync` via remote-direct: the ADR 0032 §2 wording is in the instruction digest and all three derived blocks; hashes re-stamped; `--all` now fails on digest/marker/shared-line drift.
- **Landed (2026-11-05):** `dogfood-retirement` (ADR 0033 D1) via remote-direct: the macOS dual-client checkpoint tooling and its temporary gate exclusion list are deleted; the preserved evidence record and its schema check remain; `dogfood-int-race` is Abandoned.
- **Landed (2026-11-05):** `herdr-surface-retirement` (M9 4 of 4) via remote-direct: Herdr plugin surfaces retired; Claude and Codex are the only supported clients.
- **Landed (2026-11-02):** `hc-guard-deny-policy` (M9 1 of 4) via remote-direct. M9 slices `herdr-client-adapter`, `herdr-native-app-hooks`, `herdr-verification` Landed; 952 Bats tests passing (offline fixtures only).
- **Next action:** M10 macOS ergonomics & conformance priorities: (1) refresh local macOS Claude/Codex plugin caches after installing updated `loom` to `~/.local/bin/loom`, (2) add additional language gate templates (TS/Node, Python, Go) and paired benchmarks, and (3) Linux CI / M10 cross-platform conformance when ready.
- **Session history:** Archived in [`archive/handoff-history.md`](archive/handoff-history.md) so this handoff stays within the 150-line cold-start budget.
