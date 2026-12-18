# Changelog

All notable changes to loom are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.1]

- M10 patch release — Zero-Node diagnostics, clean plugin packaging, and fast Rust test suite (macOS arm64):
  - Removed the stale `node>=18` check from `loom doctor` (`src/doctor.rs` & `tests/integration/loom_doctor.rs`), making the runtime and local toolchain 100% Node-free.
  - Added [`plugins/loom/.claude-plugin/icon.png`](plugins/loom/.claude-plugin/icon.png) and removed untracked `.DS_Store` files so `claude plugin validate --strict` passes with zero warnings.
  - Consolidated all 22 Rust integration suites into `tests/integration/` (`1,088` tests total), added APFS `clonefile(2)` / cached external stubs, in-process `loom::validate::run_captured` with first-parent commit ancestry caching, and direct `loom coord` dispatch in `loom land`, cutting dual-Bash `scripts/check` runtime from `15m13s` (Bats) / `3m36s` to ~`1m38s`.

## [0.4.0]

- M10 — Native Rust runtime, autopilot runner, Tier 3 host execution, and stack gates (macOS arm64):
  - Migrated all runtime helpers, hooks, `loom launch-role`, and zero-Node `loom validate` into the native Rust `loom` binary (`target/release/loom` / `~/.local/bin/loom`), keeping thin POSIX Bash 3.2+ shims.
  - Enabled Tier 3 authoring-only execution on Orca (`orca >= 1.4.250`) and Herdr (`hc >= 0.1.16`) with per-step `.rc` exit sentinels and isolated POSIX cross-family evaluator delegation (ADR 0036).
  - Automated `loom run` loop orchestration with `--eval-workspace`, `--no-eval-workspace`, `--finder-cmd`, 3-finder `local-review`, sanitized `loom-eval-workspace` gating, and automated `finalize`.
  - Enforced real risk-tiered workflow profiles (`light`, `standard`, `strict`) and default single-commit squash landing via `loom-land` (ADR 0028, ADR 0035), plus optional `loom decide` integration.
  - Shipped verified Go (`go.md`), Node/TypeScript (`node.md`), and Python (`python.md`) stack gate templates alongside `rust.md` and `shell.md`.

## [0.3.0]

- M9 — Extended harness support and release conformance:
  - Admitted Herdr host adapter (`hc-host/v1`) via `loom-host-hc` observation and cleanup helper.
  - Admitted Orca host adapter (`orca-host/v1`) via `loom-host-orca` observation and cleanup helper.
  - Admitted Antigravity model adapter (`antigravity-plugin-root/v1`) with model provider family resolution.
  - Implemented model-family-aware cross-family evaluation rotation and routing persistence (`--author-model`, `--routing-file`).
  - Implemented host harness evaluator governance: host interactive authoring with evaluator delegation to independent, sanitized POSIX workspaces.
  - Updated release evidence schema and repository validation for 5-harness release conformance.

## [0.2.0]

Unreleased: this section records the changes leading to v0.2.0; it does not claim
the release has shipped.

- M0 — Baseline & multi-client proof: reproducible local gate (`scripts/check`),
  four-cell hosted CI, static Claude Code and Codex packaging contracts, and verified
  native lifecycle (install, hook wire, helper resolution, uninstall).
- M1 — Coordinator safety: centralized identifier validation, ABA-safe git-ref CAS
  locking, atomic claims, ownership re-adoption, and background lease renewal in
  `loom-coord`.
- M2 — Remote publication landing boundary: remote publication as the sole landing
  authority via `loom-land`, push-destination verification, and receipt binding.
- M3 — Identity guards & PreCompact backstop: raw-command identity scanning,
  post-command verification (`loom-verify-identity`), and per-session write-ahead
  PreCompact backstops.
- M4 — Local review orchestration: Loom-owned review finders and deterministic findings
  assembly (`loom-review`) with no external plugin dependency.
- M5 — Evaluation trust model: sanitized evaluation workspaces, bounded gate reruns in
  isolated scratch workspaces, and schema-valid evaluation recording
  (`loom-eval-workspace`).
- M6 — Executable checks & living document shape: foundation diagnostics (`loom doctor`),
  mechanical documentation-state validation (`validate-repository.mjs --all`), and
  living-document shape rules.
- M7 — Packaging conformance: root MIT `LICENSE`, this changelog, a supported-platforms
  and prerequisites section in the README, and `--all` validation of both files.
