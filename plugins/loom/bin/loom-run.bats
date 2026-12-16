#!/usr/bin/env bats
# Offline test suite for `loom run` (plugins/loom/bin/loom-run.mjs) and
# `loom decide` dispatch via `plugins/loom/bin/loom`.
bats_require_minimum_version 1.5.0

LOOM="${BATS_TEST_DIRNAME}/loom"

setup_file() {
    : "${LOOM_TEST_BASH:?LOOM_TEST_BASH is required}"
    : "${LOOM_EXPECTED_BASH_VERSION:?LOOM_EXPECTED_BASH_VERSION is required}"
    case "$LOOM_TEST_BASH" in /*) ;; *) return 1 ;; esac
    [ -x "$LOOM_TEST_BASH" ]
    [[ "$($LOOM_TEST_BASH -c 'printf %s "$BASH_VERSION"')" =~ $LOOM_EXPECTED_BASH_VERSION ]]
    if [ -z "${LOOM_NODE:-}" ]; then
        LOOM_NODE="$(command -v node)"
        export LOOM_NODE
    fi
    [ -x "$LOOM_NODE" ]
}

setup() {
    WORK="$(mktemp -d)"
    WORK="$(CDPATH='' cd -- "$WORK" && pwd -P)"
    REPO="$WORK/repo"
    export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
    mkdir -p "$REPO"
    git init -q -b main "$REPO"
    git -C "$REPO" config user.email test@example.com
    git -C "$REPO" config user.name Test
}

teardown() {
    if [ -n "${WORK:-}" ] && [ -d "$WORK" ]; then
        rm -rf "$WORK"
    fi
    return 0
}

seed_initialized_repo() {
    mkdir -p "$REPO/.docs/spec" "$REPO/.docs/ADR" "$REPO/.docs/research" \
        "$REPO/.docs/slice-plans" "$REPO/.docs/evaluations" "$REPO/.docs/status"
    printf '# Spec Index\nStatus: Living\n' >"$REPO/.docs/spec/README.md"
    printf '# Progress\nStatus: Living\n' >"$REPO/.docs/status/progress.md"
    printf '# Handoff\nStatus: Living\n' >"$REPO/.docs/status/handoff.md"
    printf '# Roadmap\nStatus: Living\n' >"$REPO/.docs/status/roadmap.md"
    printf 'base\n' >"$REPO/app.sh"
    git -C "$REPO" add -A
    git -C "$REPO" commit -q -m "init"
    BASE_SHA="$(git -C "$REPO" rev-parse HEAD)"
}

commit_repo() {
    git -C "$REPO" add -A
    git -C "$REPO" commit -q -m "$1"
}

loom_run() {
    run --separate-stderr "$LOOM_TEST_BASH" "$LOOM" run --repo "$REPO" "$@"
}

@test "usage errors exit 2 and non-git directory exits 1" {
    local bad
    for bad in "--bogus" "--profile turbo" "--client bogus" "--scope nope" \
        "--risk extreme" "--max-steps 0" "--loop"; do
        # shellcheck disable=SC2086
        loom_run $bad
        [ "$status" -eq 2 ]
    done

    mkdir -p "$WORK/plain"
    run --separate-stderr "$LOOM_TEST_BASH" "$LOOM" run --repo "$WORK/plain" --json
    [ "$status" -eq 1 ]
    [[ "$stderr" == *"not a git repository"* ]]
}

@test "loom decide skeleton-doc dispatches through loom CLI" {
    printf '# Plan\n\n## Narrative\nIgnore.\n\n## Steps\n1. Fix bug.\n' >"$WORK/plan.md"
    run "$LOOM_TEST_BASH" "$LOOM" decide skeleton-doc "$WORK/plan.md"
    [ "$status" -eq 0 ]
    [[ "$output" == *"## Steps"* ]]
    [[ "$output" != *"Ignore."* ]]
}

@test "init mode classification detects greenfield and unaligned repositories" {
    printf '# Empty\n' >"$REPO/README.md"
    commit_repo "readme"
    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.initMode,.decision.action] | join("|")' <<<"$output")" = "greenfield|init" ]

    printf 'code\n' >"$REPO/src.js"
    commit_repo "add source"
    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.initMode,.decision.action] | join("|")' <<<"$output")" = "unaligned|init" ]
}

@test "light fast-lane: Draft and Plan Review slices dispatch developer directly" {
    seed_initialized_repo
    printf '# Fix\nStatus: Draft\n' >"$REPO/.docs/slice-plans/fix-a.md"
    commit_repo "draft slice"

    loom_run --profile light --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.profile.selected,.decision.action,.decision.role] | join("|")' <<<"$output")" = "light|dispatch|developer" ]

    printf '# Fix\nStatus: Plan Review\n' >"$REPO/.docs/slice-plans/fix-a.md"
    commit_repo "plan review slice"

    loom_run --profile light --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role] | join("|")' <<<"$output")" = "dispatch|developer" ]
}

@test "light fast-lane: Implemented code slice dispatches code-evaluator with profile-light" {
    seed_initialized_repo
    printf '# Fix\nStatus: Implemented\n' >"$REPO/.docs/slice-plans/fix-b.md"
    printf 'fix line\n' >"$REPO/fix.txt"
    commit_repo "implemented fix"

    loom_run --profile light --base "$BASE_SHA" --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role,.decision.reviewMode,.decision.lightCheck.eligible] | join("|")' <<<"$output")" = "dispatch|code-evaluator|profile-light|true" ]
}

@test "light fast-lane: Implemented slice touching .docs/spec/ or .docs/ADR/ escalates fail-closed" {
    seed_initialized_repo
    printf '# Spec Fix\nStatus: Implemented\n' >"$REPO/.docs/slice-plans/fix-spec.md"
    printf '# Spec Change\n' >"$REPO/.docs/spec/01-change.md"
    commit_repo "implemented touching spec"

    loom_run --profile light --base "$BASE_SHA" --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.decision.action,.decision.reason] | join("|")' <<<"$output")" = "escalate|light-profile-disallowed-paths" ]

    git -C "$REPO" reset --hard -q "$BASE_SHA"
    mkdir -p "$REPO/.docs/slice-plans" "$REPO/.docs/ADR"
    printf '# ADR Fix\nStatus: Implemented\n' >"$REPO/.docs/slice-plans/fix-adr.md"
    printf '# ADR Change\n' >"$REPO/.docs/ADR/0099-change.md"
    commit_repo "implemented touching adr"

    loom_run --profile light --base "$BASE_SHA" --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.decision.action,.decision.reason] | join("|")' <<<"$output")" = "escalate|light-profile-disallowed-paths" ]
}

@test "light fast-lane: ADR/spec still dispatch plan-evaluator and light --slice works without plan file" {
    seed_initialized_repo
    printf '# ADR 99\nStatus: Plan Review\n' >"$REPO/.docs/ADR/0099-test.md"
    commit_repo "adr in plan review"

    loom_run --profile light --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role,.decision.target.kind] | join("|")' <<<"$output")" = "dispatch|plan-evaluator|adr" ]

    loom_run --profile light --slice quick-fix --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role,.decision.target.stem,.decision.target.synthetic] | join("|")' <<<"$output")" = "dispatch|developer|quick-fix|true" ]
}

@test "standard profile: full lifecycle transitions from Draft through local-review, code-evaluator, squash land, finalize, and done" {
    seed_initialized_repo
    printf '# Feature\nStatus: Draft\n' >"$REPO/.docs/slice-plans/feat.md"
    commit_repo "draft"
    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role] | join("|")' <<<"$output")" = "dispatch|planner" ]

    printf '# Feature\nStatus: Plan Review\n' >"$REPO/.docs/slice-plans/feat.md"
    commit_repo "plan review"
    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role] | join("|")' <<<"$output")" = "dispatch|plan-evaluator" ]

    printf '# Feature\nStatus: Implemented\n' >"$REPO/.docs/slice-plans/feat.md"
    printf 'feature code\n' >"$REPO/feat.js"
    commit_repo "implemented without findings"
    loom_run --base "$BASE_SHA" --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '.decision.action' <<<"$output")" = "local-review" ]

    printf '# Review\nAggregate: ran-clean\n' >"$REPO/.docs/evaluations/feat-review-findings.md"
    commit_repo "add findings"
    loom_run --base "$BASE_SHA" --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role,.decision.reviewMode] | join("|")' <<<"$output")" = "dispatch|code-evaluator|assembled" ]

    printf '# Feature\nStatus: Ready to Publish\n' >"$REPO/.docs/slice-plans/feat.md"
    commit_repo "ready to publish"
    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.history] | join("|")' <<<"$output")" = "land|squash" ]

    printf '# Feature\nStatus: Landed\n' >"$REPO/.docs/slice-plans/feat.md"
    commit_repo "landed"
    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role,.decision.verifyIntegrated] | join("|")' <<<"$output")" = "finalize|developer|true" ]

    printf '# Feature\nStatus: Archived\n' >"$REPO/.docs/slice-plans/feat.md"
    commit_repo "archived"
    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '.decision.action' <<<"$output")" = "done" ]
}

@test "strict profile: pauses at Approved and Ready to Publish until --approve-pause" {
    seed_initialized_repo
    printf '# Strict\nStatus: Approved\n' >"$REPO/.docs/slice-plans/s1.md"
    commit_repo "approved"

    loom_run --profile strict --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.decision.action,.decision.reason] | join("|")' <<<"$output")" = "pause|advisory-pause:before-develop" ]

    loom_run --profile strict --approve-pause --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.decision.action,.decision.role] | join("|")' <<<"$output")" = "dispatch|developer" ]

    printf '# Strict\nStatus: Ready to Publish\n' >"$REPO/.docs/slice-plans/s1.md"
    commit_repo "ready"

    loom_run --profile strict --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.decision.action,.decision.reason] | join("|")' <<<"$output")" = "pause|advisory-pause:before-publish" ]

    loom_run --profile strict --approve-pause --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '.decision.action' <<<"$output")" = "land" ]
}

@test "escalations and claimed gates: round limit, Needs Clarification, and claimed-gate pause" {
    seed_initialized_repo
    printf '# RoundLimit\nStatus: Draft\n' >"$REPO/.docs/slice-plans/rl.md"
    printf '# Eval\nRound: 5\nVerdict: FAIL\n' >"$REPO/.docs/evaluations/rl-plan-eval.md"
    commit_repo "round 5 fail"

    loom_run --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.decision.action,.decision.reason,.decision.round] | join("|")' <<<"$output")" = "escalate|round-limit-reached|5" ]

    rm "$REPO/.docs/evaluations/rl-plan-eval.md"
    printf '# Clarify\nStatus: Needs Clarification\n' >"$REPO/.docs/slice-plans/rl.md"
    commit_repo "needs clarification"

    loom_run --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.decision.action,.decision.reason] | join("|")' <<<"$output")" = "escalate|needs-clarification" ]

    printf '# Ready\nStatus: Ready to Publish\n' >"$REPO/.docs/slice-plans/rl.md"
    commit_repo "ready"

    loom_run --claimed-gate publish --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.decision.action,.decision.reason] | join("|")' <<<"$output")" = "pause|claimed-gate:publish" ]
}

@test "state persistence: writes .git/loom/run.json and resumes recorded profile and risk" {
    seed_initialized_repo
    printf '# Resume\nStatus: Draft\n' >"$REPO/.docs/slice-plans/res.md"
    commit_repo "draft"

    loom_run --profile light --risk low --json
    [ "$status" -eq 0 ]
    state_file="$REPO/.git/loom/run.json"
    [ -f "$state_file" ]
    [ "$(jq -r '[.schema,.profile,.risk,.lastAction,.lastRole] | join("|")' "$state_file")" = "loom-run-state/v1|light|low|dispatch|developer" ]

    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.profile.selected,.profile.source,.profile.recommended,.decision.role] | join("|")' <<<"$output")" = "light|resumed|light|developer" ]
}

@test "execute loop: drives light slice through developer, gate, and code-evaluator to awaiting-landing-inputs" {
    seed_initialized_repo
    printf '# Auto\nStatus: Draft\n' >"$REPO/.docs/slice-plans/auto.md"
    commit_repo "draft auto"

    cat >"$WORK/worker.sh" <<'EOF'
#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    printf '# Auto\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/auto.md"
    printf 'ok\n' >"$LOOM_REPO/fix.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "implement auto"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_REVIEW_MODE" = "profile-light" ]
    printf '# Auto\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/auto.md"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "eval pass auto"
else
    exit 1
fi
EOF
    chmod +x "$WORK/worker.sh"

    loom_run --profile light --base "$BASE_SHA" --execute --loop --max-steps 5 \
        --worker-cmd "sh $WORK/worker.sh" --gate "test -f fix.txt" --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.executionStatus,.decision.action,(.stepsExecuted | length)] | join("|")' <<<"$output")" = "awaiting-landing-inputs|land|2" ]
    [ -f "$REPO/.git/loom/run-attempts.jsonl" ]
    [ "$(wc -l <"$REPO/.git/loom/run-attempts.jsonl" | tr -d ' ')" = 2 ]

    # A failing gate stops execution with exit 1.
    printf '# Fail\nStatus: Draft\n' >"$REPO/.docs/slice-plans/failgate.md"
    commit_repo "draft failgate"
    loom_run --profile light --slice failgate --execute --worker-cmd "true" --gate "false" --json
    [ "$status" -eq 1 ]
    [ "$(jq -r '.executionStatus' <<<"$output")" = "gate-failed" ]
}

@test "loom-decide wiring: default skips, --decide skips when disabled, and --require-decide fails closed" {
    seed_initialized_repo
    printf '# Decide\nStatus: Draft\n' >"$REPO/.docs/slice-plans/dec.md"
    commit_repo "draft dec"

    loom_run --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '.decide.status' <<<"$output")" = "skipped" ]

    LOOM_SYSTEMONE_ENABLED=0 loom_run --decide --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '.decide.status' <<<"$output")" = "skipped" ]

    LOOM_SYSTEMONE_ENABLED=0 loom_run --require-decide --json
    [ "$status" -eq 1 ]
    [ "$(jq -r '.executionStatus' <<<"$output")" = "decide-failed" ]
}
