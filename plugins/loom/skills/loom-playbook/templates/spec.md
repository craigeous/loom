# <NN> — <Spec Title>

Status: Draft
Target size: <= 250 lines (split by subsystem/capability when larger)

<One-paragraph statement of what this spec covers and what single problem it solves.>

## Authority

<Accepted ADR(s) for durable architectural or cross-cutting decisions (runtime, storage/persistence, security boundaries, shared contracts); or an explicit owner brief / issue / approved research note for routine feature or subsystem specs. No ADR is required unless introducing a durable architectural choice.>

## Contracts & Interfaces

<Concrete inputs, outputs, CLI flags, API/file schemas, exit codes, data shapes, and state transitions. Prefer exact signatures, tables, and examples over prose. This is "intended design," not a status log — it is frozen once approved and changed only via a focused planning cycle.>

## Invariants & Acceptance Criteria

- **AC-1:** <Mechanically testable invariant or observable behavior that slice-plan tests can verify 1:1.>
- **AC-2:** <Mechanically testable invariant or observable behavior.>

## Edge Cases & Failure Modes

<Explicit behavior for invalid inputs, missing dependencies, timeouts, concurrency/locks, and fail-closed errors/exit codes.>

## Out of Scope & Non-Goals

<What this spec deliberately does NOT cover and where the threat-model boundary sits (reference `.docs/spec/00-overview.md` `## Non-goals` where applicable).>

## Notes

<Dated pre-draft clarifications, review questions, and owner resolutions. Resolutions are marked, not deleted. (Formal verdicts stay in `evaluations/`, not here.)>

## Revision Log

<!--
Revision rule: when revising this spec after a Plan Review FAIL, clarification, or
focused spec amendment, update the canonical sections above IN PLACE. Never append
competing "## Round N" or "## Amendment" sections; record the delta below.
-->

| Revision | Summary of in-place changes |
|---|---|
| 0 | Initial draft |
