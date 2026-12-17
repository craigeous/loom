# 0036 — Host-Aware Authoring Execution and Guard Parity for Orca and Herdr (`hc`)

Status: Accepted
Date: 2026-12-16

## Context

[ADR 0031](0031-herdr-as-an-hc-driven-client.md) and [ADR 0034](0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md) admitted Orca (`floor: 1.4.250`) and Herdr (`hc`, `floor: 0.1.16`) into Loom's `v0.3.0` matrix as outer host harnesses while leaving role `launch` disabled (`"launch": "unsupported"`) pending verified CLI probes and native runner orchestration, and adding an orchestrator-only guard only for `hc`.

With the native Rust CLI established under [ADR 0035](0035-native-rust-cli-and-tiered-workflow-profiles.md), grounded in the approved [Orca and Antigravity runtime reference](../research/2026-11-08-orca-and-antigravity-runtime-reference.md), [Herdr (`hc`) runtime reference](../research/2026-11-01-hc-agent-runtime-reference.md), and the [repository improvement plan](../repository-improvement-plan.md), verified `orca` (`1.4.250+` / `1.4.311`) and `hc` (`0.1.16`) lifecycle primitives (`terminal create|show|wait|read|close`, `agent launch`, `worktree current|create|set|rm`, and `hc run --bg|get|wait|read|label|kill|rm`) enable `loom run` and host helpers to detect Orca/Herdr automatically, surface UI/worktree status, and drive authoring role sessions inside live host terminals while strictly preserving isolated blind evaluation.

## Decision

1. **Authoring-Only Host Launching (`launch: "authoring-only"`):**
   - Updates `loom-host-binding-v1` (`plugins/loom/adapters/hosts/{orca,hc}-host-v1.json` and matching `v0.3.0` fixtures) from `"launch": "unsupported"` to `"launch": "authoring-only"` and expands `reachableVerbs` to include verified launch, worktree, read, and label verbs while keeping pinned floors (`orca >= 1.4.250`, `hc >= 0.1.16`) unchanged.
   - `loom host-orca launch` and `loom host-hc launch` verify CLI floors before launch and permit **only** authoring roles (`researcher`, `planner`, `developer`). Both helpers **fail closed (`exit 2`)** without calling the host CLI if given an evaluator role (`plan-evaluator`, `code-evaluator`).

2. **Reaffirmed Mandatory Evaluator Isolation (Reaffirms ADR 0031 §5 & ADR 0034 §2):**
   - Evaluator roles (`plan-evaluator`, `code-evaluator`) MUST never run inside Orca or Herdr (`hc`) terminal sessions.
   - In `loom run --execute`, even when `--host orca`, `--host hc`, or `--host auto` resolves to a host harness, evaluator steps execute exclusively via isolated POSIX subprocesses with all `ORCA_*`, `HC_*`, `HERDR_*`, `LOOM_ORCA_BIN`, and `LOOM_HC_BIN` environment variables scrubbed and cross-family provenance verified via `routing.json`.
   - Before any `hc`-hosted authoring session completes a step, Loom explicitly kills and removes the host terminal (`hc kill` + `hc rm`) so no author terminal lingers before evaluation.

3. **Dedicated Host Diagnostics (`loom host <detect|status>`) & Guard Parity:**
   - Adds `loom host detect|status` for host auto-detection (`ORCA_*` -> `orca`, `HC_TERMINAL_ID` -> `hc`, else `direct`) and floor/reachability probing while keeping `loom-doctor-report/v1`'s 11-check schema untouched.
   - Extends `role-governance-guard` (ADR 0031 §4) with a symmetric deny-by-default `orca` guard: non-orchestrator roles (`LOOM_ROLE` set and not `orchestrator`) are blocked from invoking `orca`, `orca-dev`, or `orca-ide`.
   - `loom run` accepts `--host auto|direct|orca|hc`, `--host-surface terminal|agent`, `--worktree`, `--worker-timeout`, and `--no-host-status`, plus built-in cross-family client synthesis when `--worker-cmd` is omitted.

## Consequences

- Running Loom inside Orca or Herdr automatically detects the active host, updates Orca worktree status/comments (`in-progress`, `in-review`, `completed`) best-effort, and lets `loom run --execute --loop` open watchable live host terminals for authoring roles.
- Blind cross-family evaluation remains strictly insulated from host IPC handles, terminal buffers, and session tokens.
- `loom-host-orca` and `loom-host-hc` remain excluded from plugin `ALLOWED_HELPERS` / `allowedHelpers` and are orchestrated by the root coordinator or `loom run` CLI.
