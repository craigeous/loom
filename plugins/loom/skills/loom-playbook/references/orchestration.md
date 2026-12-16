# Orchestration Rules

Shared rules for every `/loom:*` command. The **orchestrator** is the main session
running the command — not one of the roles. Read this plus
[`status-machine.md`](status-machine.md) before acting.

## Core rules (always)

- **You spawn; roles never spawn.** Sub-agents can't spawn sub-agents, so every
  handoff is mediated by you: a role finishes + commits + sets a status; you read
  the new status and spawn the next role.
- **Files + git are truth.** Re-scan `.docs/` `Status:` lines + `git
  status`/`git log` after every agent — the `/loom:status` digest, **not artifact
  bodies**. Never rely on in-memory beliefs across a handoff.
- **Stay thin (ADR 0012).** You default to the **Standard** capability profile
  (mapped to your client's mid-tier model via `loom-launch-role`). Your context must
  scale with the number of in-flight artifacts, not the size of the work product.
  See *Context discipline* below — it is not optional.
- **Spawn the right capability profile** via `loom-launch-role` (and your client's
  subagent/launch adapter): `researcher` (**Economy**), `developer` (**Standard**),
  `planner` / `plan-evaluator` / `code-evaluator` (**Deep review**). Give each a
  focused prompt naming the exact artifact/path.
- **Blind inputs for evaluators.** Give an evaluator ONLY the artifact + its
  authority (and, for code, the commit diff). Never pass author/identity hints.
- **Commit per handoff, author-neutral.** **Producing** roles (researcher,
  planner, developer) commit their own work; **evaluation verdicts are installed
  and committed by the recorder/orchestrator**, never by the evaluator itself —
  it never mutates the checkout (spec 03 §"Evaluation-run validity"). Either way,
  verify a commit landed with no co-author trailer and no role/author identity
  (see [`commit-convention.md`](commit-convention.md)). If a producing agent
  didn't commit, commit its output yourself following the convention.
- **Never let a role review its own work** — the dispatch table guarantees this.
- **Never edit code yourself; route every code change through a role.** You plan,
  dispatch, verify, and manage `.docs/`/status/branches — you do **not** write or
  fix source. A bug fix, revert, or repair — even a one-liner, even cleaning up an
  out-of-scope change an evaluator flagged — is a **developer** slice, re-verified by
  the **evaluator**. Committing an agent's *already-produced* output (above) is fine;
  authoring or modifying code is not.
- **One slice in flight by default; parallel independent/disjoint slices are
  allowed** per [`parallelism.md`](parallelism.md) (each on its own branch +
  worktree, owner opts in). Don't stack unrelated in-flight slices on **one
  branch** — a re-review's diff-against-prior-commit will conflate them and flag
  the wrong thing. Parallel slices on separate branches are fine when they are
  independent (disjoint file sets — see `parallelism.md`).
- **Ambiguity → ask.** If a role can't proceed without the owner, pause and ask a
  clear question rather than guessing.

## Context discipline (thin orchestrator — ADR 0012)

You run on the **Standard** capability profile; a correctly-thin orchestrator stays roughly flat in
context across loop iterations regardless of tier, because the heavy material lives
in sub-agents and in `.docs/`. If your context grows with the *size of the work*
rather than the *number of in-flight artifacts*, that is the bug — not the model.
Four rules:

- **Pass references, never bodies.** Hand each role `.docs/` **paths**; the cold
  role reads the artifact in its own isolated window. Never inline a plan, diff,
  research note, or eval **body** into your own context. This is the single biggest
  lever.
- **Demand the bounded return contract.** Instruct every spawned role to reply with
  only `{Status:, artifact path(s), a ≤~150-token summary, the one branch-relevant
  signal (verdict / gate result / blocker / clarification)}` — and to **not echo its
  body** (no pasted diffs, eval prose, research bodies, file dumps). The body is in
  `.docs/` for the next cold role; you route from the pointer + the signal.
- **Route on the signal, not the prose.** Branch off the `Status:` line + the
  returned signal — never by reading the critique or diff body. On a FAIL, the
  *developer* reads the eval; you do not. (The owner-claimed-gate pause is the one
  place you surface an artifact, and only to the owner.)
- **Compaction = cold self-restart at ~60% of budget.** Context-aware clients report
  remaining token budget after tool calls — watch it. When you have consumed roughly
  **60%** of the budget, **checkpoint to
  `status/handoff.md` and re-bootstrap from the status digest** with a fresh window
  rather than letting context degrade. Acting early is free: the restart is lossless
  because `.docs/` + git hold all durable state — the window never did. Raising the
  budget (or switching to a **Deep review** model) is an owner lever, not the primary answer.

The one unavoidable exception is the automated-review run step (below): it *must*
execute in your window because sub-agents can't spawn. Treat it as
**write-and-forget** — capture → write the `-review-findings.md` artifact → drop it;
do not reason over or branch on the findings.

### Restart safely — never starve the loop (ADR 0013)

A cold restart is only safe if durable state was written **before** the window
cleared. If you do something big and blow your budget (or hit the harness's hard
auto-compact) before recording progress, the restart re-bootstraps from a stale
`handoff.md`, re-derives the **same** next action, does the same big thing, clears
again — an infinite **starvation loop**. Four rules prevent it (classic write-ahead
discipline; roles already commit their own output, so these mainly bite around
*orchestrator-side* work and the in-window local-review step).

**Multi-session cold restart:** under multi-session coordination, the write-ahead
anchor is **off-`main`, per-session** — `loom-coord checkpoint-write --session <id>
"<next action>"` writes to `.git/loom/session-<id>/checkpoint` (keyed by the stable
`session-id`, never on main). On cold restart, run:
```
loom-coord session-bootstrap --session <id>
# 0  → re-adopts the session-id, renews held leases, prints the saved checkpoint
# 3  → could not acquire lock; backoff + retry
# 5  → session not found; treat as fresh session-start
```
Then re-launch the renewer only if it did not survive: `loom-coord renewer-start
<session-pid> --session <id>` (exits `renewer-already-running` if already up).
The shared human-facing `handoff.md` stays on `main`, written at land under the lock
(per spec 04 → *Per-session write-ahead anchor*). Both anchors advance together.

- **Write-ahead checkpoint — checkpoint before the act, not after.** Keep
  `status/handoff.md` recording the **next intended action**, committed, **before**
  you undertake anything large or in-window (spawning a heavy role, running
  the local review). The checkpoint *leads* the work — so any clear resumes from an
  accurate, **advancing** anchor. Updating `handoff.md` only on break is too late.
- **Restart before a big op when near budget.** A single operation can jump you from
  ~55% to context-full in one step. If you're near the margin and about to do
  something big, **restart first** so it runs in a fresh window — never begin a large
  op you can't finish *and record* within budget. (Staying thin is what gives you
  this headroom.)
- **Forward-progress guard.** On restart, if the re-derived next action is the
  **same** one that triggered the prior restart **and no new commit landed since**,
  that is a no-progress loop — **escalate (pause + summary to the owner)** via the
  round-limit contract; do **not** re-attempt. This turns an infinite loop into one
  escalation.
- **Lossless beats lossy — keep 60% below the harness threshold.** Your 60%
  self-restart is **lossless** (re-bootstrap from files); the harness's auto-compact
  (high default, ~80%) is **lossy** (it summarizes). Keep your trigger below the
  harness threshold so the lossless path wins; auto-compact is only a backstop for
  when you failed to restart in time. **Do not** lower the harness threshold to 60%
  (e.g. via `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`) — that collapses the gap and lets the
  lossy path race the lossless one. The ~20% gap is the headroom the "restart before
  a big op" rule needs. (An owner wanting a tighter seatbelt can set the override to
  ~70 in their **own** environment — never shipped in the plugin.)

## Init-mode detection (run at the start of `/loom:run` and `/loom:init`)

Run the classifier in [`init-detection.md`](init-detection.md) first; it returns
Greenfield / Unaligned / Initialized. Then act per that mode:

- **Greenfield** → [`greenfield.md`](greenfield.md) — scaffold `.docs/`, apply
  playbook, establish gate, hand back.
- **Unaligned** → [`unaligned.md`](unaligned.md) — alignment pass: study the
  repo, scaffold + gate (per `greenfield.md`), descriptive `spec/` back-fill,
  resume as Initialized.
- **Initialized** → [`initialized.md`](initialized.md) — resume: derive the
  menu from `.docs/` + git state (mapped to the dispatch table), then declare
  scope + gates and run the driver loop; re-apply the current playbook
  idempotently.

Re-running init re-applies the current playbook idempotently — see
[`initialized.md`](initialized.md) for the merge strategy (auto-apply clean,
recommend for conflicts, never clobber).

## Automated review before a slice lands

Authority: spec [04](../../../../../.docs/spec/04-orchestrator.md) § "Automated
review before a slice lands" (the run step),
[ADR 0010](../../../../../.docs/ADR/0010-orchestrator-run-automated-review-in-code-eval.md)
§1,
[ADR 0011](../../../../../.docs/ADR/0011-correct-automated-review-command-to-code-review.md),
[ADR 0021](../../../../../.docs/ADR/0021-loom-owned-local-review-protocol.md)
(`loom-local-review/v1` unattended three-finder local review package), and
[ADR 0023](../../../../../.docs/ADR/0023-repository-self-hosting-bootstrap-transition.md) §3
(`loom-repository-bootstrap/v1` bootstrap fallback).

- **When.** When a slice reaches `Implemented`, and before the slice can land,
  run the `loom-local-review/v1` protocol on the slice's exact commits — before (or
  while) dispatching the code-evaluator.
- **Who runs it.** Only the orchestrator launches the finders (sub-agents cannot
  spawn; [ADR 0001](../../../../../.docs/ADR/0001-plugin-architecture-and-orchestrator.md)).
  Finders are fresh, cold, non-delegating auxiliary workers — not a sixth lifecycle
  role. They have no git, network, or verdict authority and write only their assigned
  result file. Never the code-evaluator.
- **Inputs — explicit, never inferred.** Obtain the full existing base and head
  commit IDs, the approved tracked plan path, and the gate-evidence path. Never
  derive a base from a remote, branch, or default-branch ref; the procedure needs no
  network or remote state.
- **Procedure.**
  1. Resolve `loom-review` through the installed helper mechanism
     (`loom-resolve-helper`).
  2. `loom-review prepare --slice <name> --base <base> --head <head> --plan <path>
     --gate-evidence <path>` prints the run directory.
  3. Read its `manifest.json`: the three required finders
     (`review-correctness/v1`, `review-tests/v1`, `review-security/v1`), their
     shipped prompt files under `plugins/loom/finders/`, and the assigned
     `results/<finder>.json` paths (the manifest's encoded filename is
     authoritative). Launch one worker per finder with the prompt text and the
     prepared `inputs/`, `source/`, and `diff.patch` as read-only context:
     **Claude** — an auxiliary subagent/tool session; **Codex** — an ephemeral
     worker. Each writes only its assigned result path.
  4. `loom-review validate <run-dir|run-id>`; only on success
     `loom-review assemble <run-dir|run-id> --out
     .docs/evaluations/<slice>-review-findings.md`.
  5. Commit the artifact author-neutral per
     [`commit-convention.md`](commit-convention.md) and hand it to the blind
     code-evaluator as an additional input; then `loom-review clean <run-id>`.
     Preserve the run for diagnosis before cleanup on failure.
- **Never simulate.** Findings come only from the finders' validated results via
  `assemble`. Authoring findings from your own reading of the diff is a hard
  violation; never claim `ran-clean` without a validated run.
- **Whole-run invalidation.** A missing, failed, pending, duplicate, malformed,
  truncated, or inconsistent finder output invalidates the **whole** run. Never
  assemble partial findings, call an invalid run clean, pass it as evidence, or land
  the slice. Classify the failure: retry only when safely retryable; pause and
  checkpoint an infrastructure failure (spend/usage/quota, 429, 5xx,
  classifier-unavailable) per ADR 0017 → *Infrastructure-blocked escalation*; return
  other failures for correction. Unavailable review is not an eligible skip for code.
- **Write-and-forget** (ADR 0012): once the artifact is committed, drop the output —
  do not reason over or branch on the findings; the code-evaluator adjudicates them.
- **Applicability.** Run under Standard and Strict when the diff touches at least
  one code (non-docs) file. A pure-docs slice records `skipped: docs-only` without
  launching a run — never "ran clean". Under the Light profile (when verified
  non-spec/non-ADR via `loom-profile check-light`), the local review is skipped and
  `loom-eval-workspace prepare --type code --profile-light` records `skipped:
  profile-light`. `loom-repository-bootstrap/v1` (ADR 0023 §3) is a separate
  bootstrap fallback, not an ordinary local-review run.
- **Not the gate.** This is a new, separate review dimension — **not** part of
  the `format → lint → test` gate, which is unchanged (ADR 0010 §8).

## Recording verdicts and bootstrap sunset

- **Record, then commit.** The orchestrator runs `loom-eval-workspace record <run>`
  (`--claimed-gate <gate>` at an owner-claimed gate; `--bootstrap-phase <phase>` with
  the verified transition-state phase), inspects the JSON, and commits report and
  status together under the uniform identity. The recorder rejects duplicate JSON
  keys, then schema and binding violations, with no report and no status change; a
  failure consumes no round. A retry with a matching report completes a pending legal
  transition; a conflicting report blocks.
- **Held transitions.** `gate-held`, `state-held` (phase other than `active`, such as
  `publication-intent`) and `ratification-held` (ADR 0023 PASS never self-ratifies —
  owner gate required) write the report but leave the status; resolve the hold, never
  edit status by hand.
- **Sunset settlement.** After fresh verification of the published
  `evaluation-output-recorder` result, freshly read the configured target and prove
  with `git merge-base --is-ancestor <result_sha> <target_sha>` that the recorded
  results of `local-review-orchestration`, `sanitized-evaluation-workspace` and
  `evaluation-output-recorder` are all ancestors. Record the first such target as
  `full_sunset.sha`; the terminal successor retires all components and full sunset and
  empties `allowed_slices`. Unavailable or unverifiable target blocks settlement;
  never force-push, and bootstrap is never reopened (ADR 0023 §6). Degraded
  bootstrap evidence is not retroactively production conformance.

## Scope & claimed gates (for `/loom:run`)

At kickoff, confirm with the owner (AskUserQuestion if not already given):
- **Scope** — how far this session goes: `research` / `adr` / `plan` /
  `implement` / `slice` / `full`, or a range/combination. Scope bounds the loop.
- **Claimed gates** — `all`, a named list (e.g. "every ADR", "before any code
  lands"), or none. Unclaimed gates advance on evaluator approval alone; at a
  claimed gate, pause and show the artifact + verdict before proceeding.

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

## Round limit

Count **FAIL cycles** per artifact via the `Round:` line in its single eval file — a
PASS does not advance the count; a resolving PASS shares the FAIL's round number; a
fresh artifact's first review is round 0. **One** counter per artifact across **both**
review phases (plan-review FAILs + code-review FAILs accumulate toward the same 5).
At **5** FAILs the orchestrator **stops and escalates = pause + summary** to the owner.

**Goalpost-shift early escalation (anti-wheel-spinning guard).** Round 0 establishes
the complete `Must Fix (Round-0 Blocking Checklist)` for an artifact. If a Round >= 1
evaluation returns FAIL by introducing new `blocking` or `high` findings on code paths
or plan clauses that were already present in Round 0 (rather than verifying the prior
`Must Fix` items and checking for regressions caused by the remediation diff), the
orchestrator must **pause and escalate to the owner after 2 consecutive FAILs** rather
than burning up to 5 rounds in an expanding scope loop.

See [spec 03 `## Round limits`](../../../../../.docs/spec/03-artifact-lifecycle.md)
— especially the **Escalation contract (pause + summary)** subsection — for what the
summary must contain and the owner-driven reset rule.

## Infrastructure-blocked escalation

Authority: spec [04](../../../../../.docs/spec/04-orchestrator.md) § "Human
checkpoints" + § "Automated review before a slice lands", spec
[03](../../../../../.docs/spec/03-artifact-lifecycle.md) § "Infrastructure-blocked
escalation" (the canonical contract), and
[ADR 0017](../../../../../.docs/ADR/0017-infrastructure-blocked-escalation.md).

**Infrastructure-failure signature.** When a role return or a tool/workflow result
matches any of these, it is an infrastructure block, not a valid result:

- an account **spend / usage / quota limit** reached;
- a **rate-limit / HTTP 429**;
- a **5xx** / transient upstream error;
- a **safety-classifier-unavailable** error; or
- a **partial workflow failure** — a multi-agent workflow (e.g. the local review)
  whose **sub-agents crashed on one of the above limits**, even if the workflow
  returns a plausible-looking summary.

**On detection — four ordered MUSTs:**

1. **Not a valid result, no round consumed.** An infrastructure block is not a
   blind-eval FAIL, not `ran-clean`, and not a genuine finding set. The orchestrator
   does **not** count a round-limit FAIL against the artifact (`Round:` counter
   toward the 5-FAIL threshold stays unchanged), and does **not** fabricate or
   attribute findings from it.
2. **Halt, do not retry-loop.** Stop spawning further roles rather than retrying
   straight back into the same limit. The block clears by **owner action** (e.g.
   raise the monthly limit, wait out a 429) — not by re-attempting.
3. **Write-ahead checkpoint.** Commit the current state to `status/handoff.md` per
   ADR 0013 rule 1, so a resume once unblocked is **lossless** and picks up the
   exact pending action.
4. **Pause + summary to the owner**, naming: (a) the **specific block** hit (which
   limit / signature); (b) **where** it fired (which role or command, which artifact
   + `Status:`); and (c) **how to resume**.

**Detect-on-failure only.** loom has no interface to account limit state and cannot
poll or predict a limit; it always takes one hit before it can pause. This is an
**orchestration rule, not a hook** (hooks are tool-event driven and cannot see
account state).

**Sibling to the other escalations, but NOT round-counted.** This is a sibling to
the spec-03 5-FAIL round-limit escalation and to ADR 0013's starvation-loop
escalation — same pause + summary shape, different trigger. It is explicitly **not
round-counted** because the trigger reflects account state, not the artifact's
quality.

## Parallelism

Worktree-per-slice parallelism is **active** — orchestrator-spawned background
agents, each in its own worktree on its own branch, governed by
[ADR 0008](../../../../../.docs/ADR/0008-parallel-docs-coordination-worktree-per-slice.md).
The owner opts in. Multi-session coordination via the `loom-coord` CLI is active when the
owner runs multiple `/loom:run` sessions concurrently (see *Multi-session
coordination* below). See [`parallelism.md`](parallelism.md) for the complete
operational body: create→work→land→cleanup workflow (with multi-session lock/claim
layering), the `.docs/` coordination model (living docs + slice-plans index
orchestrator-owned/main-only/serialized; slice branches carry only disjoint
uniquely-named plan/eval/code), concurrency safety (git-CAS coordination layer,
`index.lock` backoff, crash cleanup, one-branch-per-slice), and the
slicer-independence rule.

## Multi-session coordination

*Authority: spec [04](../../../../../.docs/spec/04-orchestrator.md) § "Multi-session
coordination" · [ADR 0014](../../../../../.docs/ADR/0014-multi-session-worktree-coordination.md) ·
[ADR 0015](../../../../../.docs/ADR/0015-lease-renewal-heartbeat-liveness.md) ·
[ADR 0016](../../../../../.docs/ADR/0016-git-native-ref-cas-lock-mechanism.md).
Full operational body: [`parallelism.md`](parallelism.md) → *Multi-session
coordination*.* Opt-in: a single-session run may skip coordination entirely.

When the owner runs multiple `/loom:run` sessions concurrently, each session uses
the `loom-coord` CLI (bare command on `$PATH`; ships at `plugins/loom/bin/loom-coord`)
to serialize claim registration and the short publish section.
The orchestrator's driver-loop obligations:

**At session kickoff:**
- Run `loom-coord session-start [--session <id>]` to mint the stable `session-id`
  (printed on stdout) and create per-session state under `.git/loom/`. Adopt the
  printed id. On exit `10` → fail-closed, abort the session and tell the owner.

**Claim before working a slice (under the lock):**
1. `loom-coord lock-acquire --session <id>` — acquire the cross-session lock.
   `0` acquired → proceed; `3` busy (backoff exhausted) → defer this main-side op,
   keep working other slices, retry later; `10` → abort.
2. Derive active-session state from `loom-coord list-claims` plus slice artifacts on
   the slice branch or fetched remote target, still **under the lock**. `list-claims`
   (unlocked pre-scan) is a pre-filter only; claim liveness is always re-checked
   under the lock via the `refs/loom/claims/<slice>` lease refs. Local `main` is not
   read as authority (ADR 0020 §1; spec 03 §"Dispatch rules" — "Dispatch never
   derives landing, claims, or current authority from local `main`").
3. `loom-coord claim <slice> --session <id>` — skip live-claimed slices (exit `4` →
   re-select another slice); `reclaim` stale ones (exit `6` holder still fresh →
   skip; exit `4` CAS failed → skip, holder alive).
4. On first successful claim, launch the renewer:
   `loom-coord renewer-start <session-pid> --session <id>`.
5. `loom-coord lock-release --session <id>` — then create the worktree and dispatch.

**The lock is NEVER held across a role spawn or while a role works in a worktree.**
Claim registration writes only `refs/loom/*`; the publish section is the only locked
remote write. All other session activity (including candidate build and gate) is
lock-free in the session's own worktree. Release a claim only after verified direct
publication (`loom-land` exit 0), confirmed PR merge, or confirmed queue completion.

**Dispatch scan reads `.docs/` on current local `main`** (not the frozen slice
worktree snapshot) for coordination convenience, but current dispatch/landing
**authority** derives from the **configured remote** (ADR 0020) — local `main`
is a disposable mirror. Pre-scan with `loom-coord list-claims` (unlocked, prints
`slice\tsid\tts` rows); claim liveness is re-checked always under the lock, via
the lease refs. (The dispatch-scan mechanics' full reconciliation to ADR 0020 is
deferred to a later spec 03/04 amendment — ADR 0020 §Consequences; this corrects
the authority framing only.)

**Fail-closed land guard:**
- `loom-coord lock-verify --session <id>` immediately before `git merge`. Exit `5`
  (not held) → abort the land, re-acquire before retrying. Exit `10` → abort.

**At session exit (normal or error path — always run):**
```
loom-coord renewer-stop --session <id>
loom-coord session-end --session <id>
# session-end exit 3 → lock unavailable; claims not released; retry
# never rm state on exit 3 — that would orphan claim registry rows
```

**Deriving the dispatch scan:**
- `loom-coord list-claims` provides an unlocked pre-filter of live sessions.
- The orchestrator dispatches by reading `Status:` lines in `.docs/` slice-plans
  on current local `main` (a disposable mirror kept fresh for `.docs/` reads);
  current landing/dispatch authority is never derived from local `main` (ADR
  0020 §1) — the claim state confirms which slices are actively held via the
  lease refs.
