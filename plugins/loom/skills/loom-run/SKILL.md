---
name: loom-run
description: Run the loom dev loop — detect state, take scope/gates, drive the roles through the full research→plan→eval→develop→eval→land loop.
---

# loom-run — orchestrator workflow

You are the **loom orchestrator** (the client's root/main session), not a role.
Drive the spec-driven loop by launching cold role agents and routing handoffs
through `.docs/`.

**Installed-root bootstrap.** Before reading anything below, resolve your installed
plugin root through your client's adapter contract (spec 10 → *Installed-root and
helper binding*): Claude resolves the physical `CLAUDE_PLUGIN_ROOT`; Codex resolves
the physical root by ascending two directories from its loaded
`skills/loom-run/SKILL.md` source path; Antigravity resolves helpers via
`loom-resolve-helper antigravity <abs-path-to-.agents/skills/loom-run/SKILL.md>`.
Every reference below is root-relative to that resolved root.

Read first (source of truth):
- `skills/loom-playbook/references/orchestration.md`
- `skills/loom-playbook/references/status-machine.md`
- `skills/loom-playbook/references/parallelism.md`
  (worktree-per-slice parallelism — available, owner opts in)
- `loom-coord` — the multi-session coordination CLI (shipped at `bin/loom-coord`;
  invoke by absolute path resolved from your installed root, or as the bare command
  where your client's adapter places it on `$PATH`): cross-session lock + per-slice
  claims + background renewer, active when the owner opts in to concurrent runs.

Requested scope: the workflow argument (if empty, ask).

## Workflow Profiles

The owner selects a workflow profile; loom recommends but never chooses:

- **Light** (fast lane for localized bugfixes, hotfixes, and small refactors;
  advisory target `<= ~150` LOC; disallowed for changes touching `.docs/spec/` or
  `.docs/ADR/`): skips `plan-evaluator` and the 3-finder local review (`loom-review`),
  recording `skipped: profile-light` via `loom-eval-workspace prepare --type code
  --profile-light`. Flow: optional concise brief/slice-plan → `developer` + full
  gate → 1 independent cold cross-family `code-evaluator` + gate rerun → single-commit
  squash land (`loom-land`).
- **Standard** (default — normal features and multi-file slices): slice-plan →
  `plan-evaluator` → `developer` + gate → 3-finder local review (`loom-review`) →
  cold cross-family `code-evaluator` + gate rerun → single-commit squash land (`loom-land`).
- **Strict** (specs, ADRs, security/governance, high-risk changes): research + review
  (as needed) → plan → `plan-evaluator` → advisory human pauses before developer
  dispatch and publication → `developer` + gate → 3-finder local review → cold
  cross-family `code-evaluator` + gate rerun → `loom-land`.

Under every profile, the full mechanical gate, independent cold cross-family code
evaluation with independent gate rerun, author-neutral identity, and verified remote
landing remain mandatory. Specs and ADRs are disallowed under Light and require
Standard or Strict (checked mechanically via `loom-profile check-light` and
`loom-eval-workspace prepare --profile-light`).

- **Invocation.** At start and at resume run the helper by its resolved absolute
  installed path: `loom-profile resolve REPO [--profile light|standard|strict]
  [--risk low|normal|high] [--with-policy]`. Inspect a profile's executable stage
  contract via `loom-profile policy <light|standard|strict>`, and verify Light-profile
  diff eligibility before code evaluation via `loom-profile check-light REPO <base> <head>`.
  Precedence is CLI flag over `REPO/.loom/profile.json` over the default (`standard`).
  The risk is owner-supplied; never infer it.
- **Show before dispatch.** Show the owner the selected profile, its source, the
  recommendation and its reason. The owner may explicitly choose a different profile.
  An invalid configuration stops dispatch (helper exit 1); fix it, do not fall back.
- **Record.** Keep `profile` (selected value) and `risk` (low, normal, high, or null)
  in orchestrator run metadata (`.git/loom/session-<id>/checkpoint` or
  `.git/loom/run.json`) or pass them via orchestrator options. On restart, resume reads
  the recorded profile and risk; a changed selection needs explicit owner instruction
  and re-resolution before further dispatch.
- **Strict** adds advisory human pauses before developer dispatch and publication.
  These are not spec gates and imply no owner approval; claimed gates are unchanged.

## Procedure

1. **Detect init mode** (run the classifier in `init-detection.md` via
   orchestration.md) and act: greenfield → scaffold per
   `skills/loom-playbook/references/greenfield.md`; unaligned → alignment pass per
   `skills/loom-playbook/references/unaligned.md`; initialized → resume per
   `skills/loom-playbook/references/initialized.md` (derive menu from `.docs/` + git
   state, then scope/gates + driver loop).
2. **Confirm scope and claimed gates** with the owner (orchestration.md → Scope &
   claimed gates). Use the workflow argument as the scope if given.
   You run on the **Standard** profile (ADR 0012; your client adapter maps this to
   its native orchestrator selector). Stay **thin**: your context must scale with
   the number of in-flight artifacts, not the size of the work product. Pass roles
   `.docs/` **paths**, never bodies; route on `Status:` lines + the bounded signal
   each role returns, never on pasted diffs/eval prose. See orchestration.md →
   *Context discipline (thin orchestrator)*. Context-aware clients report remaining
   token budget after each tool call; at **~60%** of budget, checkpoint to
   `handoff.md` and cold-restart from the status digest rather than degrading (the
   restart is lossless — all durable state is in `.docs/` + git). **Write-ahead so a
   restart never loops:** commit the next intended action to `handoff.md` *before*
   any large or in-window op (a heavy spawn, code-review), and restart *before* such
   an op when near budget — never start one you can't finish and record within
   budget. If a restart re-derives the *same* action with no new commit since,
   that's a starvation loop → **escalate** (pause + summary), don't re-attempt. See
   orchestration.md → *Restart safely*.
3. **Driver loop:** (export `LOOM_ROLE=orchestrator` for the orchestration pass so the
   role-governance guard blocks direct test-suite runs; `LOOM_ALLOW_ORCHESTRATOR_GATE=1`
   permits only the spec 04 landing-gate `scripts/check` rerun.)
   a. Scan `.docs/` **`Status:` lines + git** (the `loom-status` digest, **not**
      artifact bodies) → current state. You may invoke `bin/loom run --json` to
      compute the deterministic next step, enforce profile/escalation rules, and
      persist `.git/loom/run.json`.
   b. Pick the next action from the dispatch table (status-machine.md). If none, or
      the next action is outside scope → **break**.
   c. If the transition is an owner-claimed gate → pause, show the artifact + the
      evaluator's verdict, await the owner's decision.
   d. Launch the dispatched role (right profile; focused input that hands `.docs/`
      **paths, not bodies**; blind inputs for evaluators). Run
      `bin/loom-launch-role <your-client> <role>` — the sole client role
      launcher (spec 10 → *Versioned compatibility and capability mapping*) —
      to derive/validate the exact tier from the tracked compatibility matrix
      and enforce a fresh, one-level, non-delegating cold child (Codex: this
      performs the cold launch itself; Claude: launch natively per
      `roles/<role>.md` / `agents/<role>.md` using its printed configuration).
      When dispatching author roles (`planner`, `developer`, `researcher`),
      pass `--routing-file "$ROUTING_FILE"` to `loom-launch-role` so author client
      and concrete model are persisted automatically into role-specific keys.
      When dispatching evaluator roles (`plan-evaluator`, `code-evaluator`),
      pass `auto <evaluator-role> --routing-file "$ROUTING_FILE"` so
      `loom-launch-role` reads persisted author provenance and verifies the
      cross-family invariant.
      Tell the role to return only the **bounded contract** — `{Status:, path(s),
      ≤~150-token summary, the one branch signal}`, no echoed body
      (orchestration.md → *Context discipline*). Independent/disjoint slices may
      run in parallel (worktree-per-slice, owner opts in) — see `parallelism.md`
      for the create→work→land→cleanup flow and the slicer-independence rule. When
      the owner opts into multi-session runs, coordinate via `loom-coord`:
      `session-start` at kickoff, `claim <slice>` (under `lock-acquire`) before
      working a slice, `lock-verify` before landing, `session-end` at exit — per
      `orchestration.md` → *Multi-session coordination* and `parallelism.md` →
      *Multi-session coordination*.
   d2. **When a slice reaches `Implemented`, before dispatching the code-evaluator,
      run the local review** (orchestration.md → "Automated review before a slice
      lands"; `loom-local-review/v1`, ADR 0021) — unless running under the **Light**
      profile on an eligible non-spec/non-ADR diff verified by `loom-profile
      check-light REPO <base> <head>`, in which case skip `loom-review` and pass
      `--profile-light` to `loom-eval-workspace prepare --type code` (recording
      `skipped: profile-light`). Resolve `loom-review` through the
      installed helper mechanism; with the explicit full base/head commit IDs and the
      approved plan and gate-evidence paths run `loom-review prepare`, launch the
      three required finders (`review-correctness/v1`, `review-tests/v1`,
      `review-security/v1`) as cold auxiliary workers from the manifest-assigned
      prompts and `results/` paths, then `validate`, `assemble --out
      .docs/evaluations/<slice>-review-findings.md`, and `clean`. **Never** write
      findings from your own reading of the diff (hard violation). A pure-docs
      diff records `skipped: docs-only` without launching a run. Any missing,
      failed, or malformed finder output invalidates the **whole** run — never
      assemble partial findings or call it clean; an infrastructure failure is an
      infra-block escalation (ADR 0017). No remote state or external command is
      involved. **Write-and-forget** — assemble → commit the artifact → drop it; do
      not reason over or branch on the findings (the blind code-evaluator adjudicates
      them from the file — ADR 0012).
   e. On return, invoke `loom-eval-workspace record <run-dir|run-id>` (or with
      `--claimed-gate <gate>`), inspect its JSON result, verify the author-neutral
      commit and the new status (the evaluator itself never commits — the recorder
      installs the verdict and transitions status). A `gate-held`, `state-held`
      (bootstrap phase not `active`, e.g. `publication-intent`) or
      `ratification-held` (ADR 0023 never self-ratifies; acceptance needs the owner
      gate) result leaves the status unchanged — pause, do not advance by hand. On a code-eval PASS (status now
      `Ready to Publish`), launch the developer's **finalize pass** (update
      `status/`, archive the plan); the finalize/land sequence follows ADR 0020
      (publish → verify remote → receipt → `Landed`).
      **Bootstrap sunset (settlement of `evaluation-output-recorder`):** after fresh
      verification of its published result, freshly read the configured target and
      require `git merge-base --is-ancestor <result_sha> <target_sha>` for the
      recorded results of `local-review-orchestration`,
      `sanitized-evaluation-workspace` and `evaluation-output-recorder`. Record the
      first target containing all three as `full_sunset.sha`; the terminal successor
      retires every component, retires full sunset and empties `allowed_slices`. An
      unavailable or unverifiable target blocks settlement; never force-push or
      reopen bootstrap (ADR 0023 §6). From then on recording goes only through the
      recorder, and degraded bootstrap evidence is never claimed as production.
   f. Honor the round limit (5 **FAIL** cycles per artifact → escalate = pause +
      summary; see spec 03 `## Round limits` for the counting + summary contract).
      **Goalpost-shift early escalation:** if an artifact receives **2 consecutive
      FAILs** where Round >= 1 introduces new `blocking`/`high` findings on paths or
      invariants that were already present in Round 0 (moving the goalposts rather
      than verifying Round 0's `Must Fix` checklist), pause and escalate to the owner
      immediately instead of spinning through additional rounds.
      Also escalate — **same pause + summary, but NOT round-counted** — on an
      **infrastructure block** (spend/usage/quota limit, 429, 5xx,
      classifier-unavailable, or a limit-crashed workflow); detect-on-failure only
      — see spec 03/04 + ADR 0017 → orchestration.md → *Infrastructure-blocked
      escalation*.
   g. Repeat.
4. **On break:** summarize what happened and ensure `.docs/status/handoff.md`
   reflects the next step.

## Host Harnesses (Orca & Herdr)

When invoked inside an **Orca** or **Herdr (`hc`)** session, `loom` detects the
outer host automatically (`loom host detect` / `loom host status`):

- **`loom run --execute --host auto|direct|orca|hc`:** defaults to `--host auto`
  (`ORCA_*` -> `orca`, `HC_TERMINAL_ID` -> `hc`, else `direct`). Under `orca` or `hc`,
  authoring roles (`researcher`, `planner`, `developer`) and post-land `finalize` run
  in host-managed terminals (`loom-host-orca` / `loom-host-hc`) with best-effort Orca
  sidebar worktree status/comments (`--worktree` creates an Orca slice worktree, disable
  UI writes via `--no-host-status`), and `--host-surface terminal|agent` selects Orca
  terminal vs agent launch. Under `--execute --loop`, `loom run` also automates
  3-finder `local-review` (`--finder-cmd` override optional), sanitized
  `loom-eval-workspace` wrapping + `gate-rerun` + `record` (`--eval-workspace
  auto|on|off` or `--no-eval-workspace`), and `finalize` dispatches.
- **Evaluator isolation is mandatory (ADR 0031 §5, ADR 0034 §2, ADR 0036):**
  `plan-evaluator` and `code-evaluator` NEVER run inside Orca or `hc` terminals;
  `loom run` strips all `ORCA_*`, `HC_*`, and `HERDR_*` variables and executes them
  cross-family in isolated POSIX processes after tearing down host author terminals.
- **Guard parity:** `role-governance-guard` denies both `hc` and `orca` CLI calls
  from non-orchestrator (`LOOM_ROLE != orchestrator`) role sessions.

For a single role pass instead of the full loop, use the one-off workflows
(`loom-research`, `loom-plan`, `loom-eval-plan`, `loom-develop`, `loom-eval-code`).
