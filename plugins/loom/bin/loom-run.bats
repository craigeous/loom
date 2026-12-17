#!/usr/bin/env bats
# Offline test suite for `loom run` (Rust binary) and `loom decide` dispatch
# via `plugins/loom/bin/loom`.
bats_require_minimum_version 1.5.0

LOOM="${BATS_TEST_DIRNAME}/loom"

setup_file() {
    : "${LOOM_TEST_BASH:?LOOM_TEST_BASH is required}"
    : "${LOOM_EXPECTED_BASH_VERSION:?LOOM_EXPECTED_BASH_VERSION is required}"
    case "$LOOM_TEST_BASH" in /*) ;; *) return 1 ;; esac
    [ -x "$LOOM_TEST_BASH" ]
    [[ "$($LOOM_TEST_BASH -c 'printf %s "$BASH_VERSION"')" =~ $LOOM_EXPECTED_BASH_VERSION ]]
}

setup() {
    unset ORCA_CLI_COMMAND LOOM_ORCA_BIN ORCA_AGENT_SESSION_ID ORCA_TERMINAL_HANDLE \
        ORCA_APP_VERSION ORCA_STRUCTURED_SESSION ORCA_AGENT_SESSION_SPAWN_TOKEN \
        ORCA_PAIRING_CODE HC_TERMINAL_ID HC_SESSION LOOM_HC_BIN \
        LOOM_CLAUDE_BIN LOOM_CODEX_BIN LOOM_AGY_BIN LOOM_LAUNCH_ROLE_AGY_BIN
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

@test "loom host detect and status report host context without leaking secret env vars" {
    run "$LOOM_TEST_BASH" "$LOOM" host detect --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.schema,.activeHost,.detectionSource,.evaluatorIsolation] | join("|")' <<<"$output")" = "loom-host-detect/v1|direct|default|isolated-posix" ]

    ORCA_AGENT_SESSION_ID=sess-123 ORCA_APP_VERSION=1.4.311 run "$LOOM_TEST_BASH" "$LOOM" host detect --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.activeHost,.detectionSource] | join("|")' <<<"$output")" = "orca|env:orca" ]

    HC_TERMINAL_ID=t7 run "$LOOM_TEST_BASH" "$LOOM" host detect --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.activeHost,.detectionSource] | join("|")' <<<"$output")" = "hc|env:hc" ]

    STUB_BIN="$WORK/stub-bin"
    mkdir -p "$STUB_BIN"
    cat >"$STUB_BIN/orca" <<'EOF'
#!/bin/sh
case "$1" in
    --version) echo "1.4.311" ;;
    status) echo '{"ok":true,"result":{"runtime":{"reachable":true}}}' ;;
    worktree) echo '{"ok":true,"result":{"worktree":{"id":"wt-1","identity":{"key":"k1"},"path":"/tmp/wt","branch":"refs/heads/main","workspaceStatus":"in-progress","comment":""}}}' ;;
    *) exit 1 ;;
esac
EOF
    cat >"$STUB_BIN/hc" <<'EOF'
#!/bin/sh
case "$1" in
    --version) echo "hc 0.1.16" ;;
    server) echo '{"live":2,"version":"0.1.16"}' ;;
    *) exit 1 ;;
esac
EOF
    chmod +x "$STUB_BIN/orca" "$STUB_BIN/hc"

    ORCA_AGENT_SESSION_ID=sess-1 ORCA_AGENT_SESSION_SPAWN_TOKEN=secret-tok ORCA_PAIRING_CODE=secret-pair \
        LOOM_ORCA_BIN="$STUB_BIN/orca" LOOM_HC_BIN="$STUB_BIN/hc" \
        run "$LOOM_TEST_BASH" "$LOOM" host status --repo "$REPO" --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.schema,.activeHost,.hosts.orca.meetsFloor,.hosts.orca.reachable,.hosts.hc.meetsFloor,.hosts.hc.reachable,.hosts.hc.liveTerminals] | join("|")' <<<"$output")" = "loom-host-status/v1|orca|true|true|true|true|2" ]
    [[ "$output" != *"secret-tok"* ]]
    [[ "$output" != *"secret-pair"* ]]
}

@test "loom run --execute --host orca routes developer via orca and code-evaluator via env-scrubbed isolated-posix" {
    seed_initialized_repo
    printf '# Orca Slice\nStatus: Draft\n' >"$REPO/.docs/slice-plans/oslice.md"
    commit_repo "draft oslice"

    STUB_BIN="$WORK/stub-orca-bin"
    ORCA_CALLS="$WORK/orca-calls.log"
    : >"$ORCA_CALLS"
    mkdir -p "$STUB_BIN"
    cat >"$STUB_BIN/orca" <<'EOF'
#!/bin/bash
printf '%s %s\n' "${1:-}" "${2:-}" >>"${ORCA_CALLS:?}"
case "${1:-}:${2:-}" in
    --version:*) echo "1.4.311" ;;
    terminal:create)
        cmd=""
        prev=""
        for a in "$@"; do
            if [ "$prev" = "--command" ]; then cmd="$a"; fi
            prev="$a"
        done
        /bin/sh -c "$cmd"
        echo '{"ok":true,"result":{"terminal":{"handle":"term_orca_1"}}}'
        ;;
    terminal:wait)
        echo '{"ok":true,"result":{"wait":{"handle":"term_orca_1","satisfied":true,"exitCode":0}}}'
        ;;
    terminal:close)
        echo '{"ok":true,"result":{"close":{"handle":"term_orca_1","tabId":"tab-1","ptyKilled":true}}}'
        ;;
    terminal:show)
        echo '{"ok":false,"error":{"code":"terminal_handle_stale"}}'
        exit 1
        ;;
    worktree:set)
        echo '{"ok":true}'
        ;;
    *) exit 99 ;;
esac
EOF
    chmod +x "$STUB_BIN/orca"

    cat >"$WORK/host-worker.sh" <<'EOF'
#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    [ "$LOOM_HOST" = "orca" ]
    printf '# Orca Slice\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/oslice.md"
    printf 'ok\n' >"$LOOM_REPO/orca.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "impl oslice"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_HOST" = "direct" ]
    [ "$LOOM_EVAL_ISOLATED" = "1" ]
    [ -z "${ORCA_AGENT_SESSION_ID:-}" ]
    [ -z "${ORCA_CLI_COMMAND:-}" ]
    [ -z "${HC_TERMINAL_ID:-}" ]
    [ -z "${HERDR_SESSION:-}" ]
    printf '# Orca Slice\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/oslice.md"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "eval oslice pass"
else
    exit 1
fi
EOF
    chmod +x "$WORK/host-worker.sh"

    ORCA_CALLS="$ORCA_CALLS" LOOM_ORCA_BIN="$STUB_BIN/orca" \
        ORCA_AGENT_SESSION_ID=sess-99 ORCA_CLI_COMMAND="$STUB_BIN/orca" \
        HC_TERMINAL_ID=t9 HERDR_SESSION=hs1 \
        loom_run --profile light --base "$BASE_SHA" --host auto --execute --loop --max-steps 5 \
        --worker-cmd "sh $WORK/host-worker.sh" --gate "test -f orca.txt" --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.host.resolved,.stepsExecuted[0].dispatchMode,.stepsExecuted[0].hostHandle,.stepsExecuted[0].hostCleanup,.stepsExecuted[1].dispatchMode,.stepsExecuted[1].hostEnvScrubbed] | join("|")' <<<"$output")" = "orca|host-orca|term_orca_1|true|isolated-posix|true" ]
    grep -qx "terminal create" "$ORCA_CALLS"
    grep -qx "terminal close" "$ORCA_CALLS"
}

@test "loom run --execute --host hc drives developer via hc and keeps evaluator isolated-posix" {
    seed_initialized_repo
    printf '# Hc Slice\nStatus: Draft\n' >"$REPO/.docs/slice-plans/hslice.md"
    commit_repo "draft hslice"

    STUB_BIN="$WORK/stub-hc-bin"
    HC_CALLS="$WORK/hc-calls.log"
    HC_ENDED="$WORK/hc-ended"
    : >"$HC_CALLS"
    mkdir -p "$STUB_BIN"
    cat >"$STUB_BIN/hc" <<'EOF'
#!/bin/bash
printf '%s\n' "${1:-}" >>"${HC_CALLS:?}"
case "${1:-}" in
    --version) echo "hc 0.1.16" ;;
    run)
        shift
        cwd=""
        prev=""
        cmd_start=0
        args=("$@")
        i=0
        while [ "$i" -lt "${#args[@]}" ]; do
            a="${args[$i]}"
            if [ "$a" = "env" ]; then
                cmd_start="$i"
                break
            fi
            if [ "$prev" = "--cwd" ]; then cwd="$a"; fi
            prev="$a"
            i=$((i + 1))
        done
        (cd "${cwd:-.}" && "${args[@]:$cmd_start}")
        echo '{"address":"t12","name":"loom-dev","state":"active"}'
        ;;
    wait) exit 0 ;;
    get)
        if [ -f "${HC_ENDED:?}" ]; then exit 3; fi
        echo '{"name":"loom-dev","state":"finished","status":"done","reported":true,"exit_code":0}'
        ;;
    kill) exit 0 ;;
    rm)
        : >"${HC_ENDED:?}"
        exit 0
        ;;
    *) exit 99 ;;
esac
EOF
    chmod +x "$STUB_BIN/hc"

    cat >"$WORK/hc-worker.sh" <<'EOF'
#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    [ "$LOOM_HOST" = "hc" ]
    printf '# Hc Slice\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/hslice.md"
    printf 'ok\n' >"$LOOM_REPO/hc.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "impl hslice"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_HOST" = "direct" ]
    [ "$LOOM_EVAL_ISOLATED" = "1" ]
    [ -z "${HC_TERMINAL_ID:-}" ]
    printf '# Hc Slice\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/hslice.md"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "eval hslice pass"
else
    exit 1
fi
EOF
    chmod +x "$WORK/hc-worker.sh"

    HC_CALLS="$HC_CALLS" HC_ENDED="$HC_ENDED" LOOM_HC_BIN="$STUB_BIN/hc" HC_TERMINAL_ID=t1 \
        loom_run --profile light --base "$BASE_SHA" --host hc --execute --loop --max-steps 5 \
        --worker-cmd "sh $WORK/hc-worker.sh" --gate "test -f hc.txt" --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.host.resolved,.stepsExecuted[0].dispatchMode,.stepsExecuted[0].hostAddress,.stepsExecuted[0].hostCleanup,.stepsExecuted[1].dispatchMode] | join("|")' <<<"$output")" = "hc|host-hc|t12|true|isolated-posix" ]
    grep -qx "kill" "$HC_CALLS"
    grep -qx "rm" "$HC_CALLS"
}

@test "loom run --execute without --worker-cmd uses built-in cross-family runners" {
    seed_initialized_repo
    printf '# Native Slice\nStatus: Draft\n' >"$REPO/.docs/slice-plans/nslice.md"
    commit_repo "draft nslice"

    STUB_BIN="$WORK/native-stubs"
    mkdir -p "$STUB_BIN"
    cat >"$STUB_BIN/codex" <<'EOF'
#!/bin/sh
set -e
[ "$LOOM_ROLE" = "developer" ]
printf '# Native Slice\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/nslice.md"
printf 'native\n' >"$LOOM_REPO/nat.txt"
git -C "$LOOM_REPO" add -A
git -C "$LOOM_REPO" commit -q -m "impl native"
EOF
    cat >"$STUB_BIN/claude" <<'EOF'
#!/bin/sh
set -e
[ "$LOOM_ROLE" = "code-evaluator" ]
printf '# Native Slice\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/nslice.md"
git -C "$LOOM_REPO" add -A
git -C "$LOOM_REPO" commit -q -m "eval native pass"
EOF
    chmod +x "$STUB_BIN/codex" "$STUB_BIN/claude"

    LOOM_CODEX_BIN="$STUB_BIN/codex" LOOM_CLAUDE_BIN="$STUB_BIN/claude" \
        loom_run --profile light --client codex --base "$BASE_SHA" --host direct --execute --loop --max-steps 5 \
        --no-eval-workspace --gate "test -f nat.txt" --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.stepsExecuted[0].client,.stepsExecuted[1].client,.stepsExecuted[1].authorFamily,.stepsExecuted[1].evaluatorFamily,.stepsExecuted[1].crossFamilyVerified] | join("|")' <<<"$output")" = "codex|claude|openai|anthropic|true" ]
}

@test "loom run --execute --host orca --worktree creates and runs in an Orca worktree" {
    seed_initialized_repo
    printf '# Wt Slice\nStatus: Draft\n' >"$REPO/.docs/slice-plans/wslice.md"
    commit_repo "draft wslice"

    STUB_BIN="$WORK/wt-stub"
    WT_DIR="$WORK/orca-wt"
    mkdir -p "$STUB_BIN"
    cat >"$STUB_BIN/orca" <<'EOF'
#!/bin/bash
case "${1:-}:${2:-}" in
    --version:*) echo "1.4.311" ;;
    worktree:create)
        git -C "${WT_MAIN:?}" worktree add -q -b loom/wslice "${WT_DIR:?}" main
        printf '{"ok":true,"result":{"worktree":{"id":"wt-id-1","path":"%s","branch":"refs/heads/loom/wslice"}}}\n' "${WT_DIR:?}"
        ;;
    worktree:set) echo '{"ok":true}' ;;
    terminal:create)
        cmd=""
        wt=""
        prev=""
        for a in "$@"; do
            if [ "$prev" = "--command" ]; then cmd="$a"; fi
            if [ "$prev" = "--worktree" ]; then wt="$a"; fi
            prev="$a"
        done
        wt_path="${wt#path:}"
        (cd "${wt_path:-.}" && /bin/sh -c "$cmd")
        echo '{"ok":true,"result":{"terminal":{"handle":"term_wt_1"}}}'
        ;;
    terminal:wait) echo '{"ok":true,"result":{"wait":{"handle":"term_wt_1","satisfied":true,"exitCode":0}}}' ;;
    terminal:close) echo '{"ok":true,"result":{"close":{"handle":"term_wt_1","tabId":"tab-1","ptyKilled":true}}}' ;;
    terminal:show) echo '{"ok":false,"error":{"code":"terminal_handle_stale"}}'; exit 1 ;;
    *) exit 99 ;;
esac
EOF
    chmod +x "$STUB_BIN/orca"

    WT_MAIN="$REPO" WT_DIR="$WT_DIR" LOOM_ORCA_BIN="$STUB_BIN/orca" \
        loom_run --profile light --host orca --worktree --execute --max-steps 1 --worker-cmd "test \"\$(pwd -P)\" = \"$WT_DIR\"" --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.host.worktreePath,.stepsExecuted[0].workerExit] | join("|")' <<<"$output")" = "$WT_DIR|0" ]
}

@test "standard autopilot: drives local-review, sanitized eval-workspace + gate-rerun, and record to Ready to Publish" {
    seed_initialized_repo
    mkdir -p "$REPO/plugins/loom/.claude-plugin"
    printf '{"name":"loom","version":"0.3.0"}\n' >"$REPO/plugins/loom/.claude-plugin/plugin.json"
    printf '# Std Slice\n\nStatus: Approved\n' >"$REPO/.docs/slice-plans/std.md"
    commit_repo "seed std slice"
    BASE_SHA="$(git -C "$REPO" rev-parse HEAD)"

    cat >"$WORK/finder.sh" <<'EOF'
#!/bin/sh
set -e
[ "$LOOM_ROLE" = "review-finder" ]
[ "$LOOM_EVAL_ISOLATED" = "1" ]
[ -d "$LOOM_REVIEW_RUN_DIR/source" ]
jq -n --slurpfile m "$LOOM_REVIEW_RUN_DIR/manifest.json" --arg id "$LOOM_FINDER_ID" '
    ($m[0]) as $m | ($m.finders[] | select(.id == $id)) as $fe |
    {
        protocol: $m.protocol,
        run_id: $m.run_id,
        manifest_sha256: $m.manifest_sha256,
        finder: {id: $id, prompt_version: $fe.prompt.version, prompt_sha256: $fe.prompt.sha256},
        base_sha: $m.base_sha,
        head_sha: $m.head_sha,
        diff_sha256: $m.diff_sha256,
        status: "ran-clean",
        findings: [],
        provenance: {
            adapter: $fe.adapter,
            model_profile: $fe.model_profile,
            started_at: "2026-01-01T00:00:00Z",
            finished_at: "2026-01-01T00:01:00Z",
            truncated: false,
            exit_status: 0
        }
    }' >"$LOOM_FINDER_OUTPUT"
EOF

    cat >"$WORK/std-worker.sh" <<'EOF'
#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    printf '# Std Slice\n\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/std.md"
    printf 'feature\n' >"$LOOM_REPO/feat.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "implement std slice"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_EVAL_ISOLATED" = "1" ]
    [ "$(pwd -P)" = "$LOOM_EVAL_SOURCE" ]
    [ ! -e "$LOOM_EVAL_SOURCE/.git" ]
    m="$LOOM_EVAL_RUN_DIR/manifest.json"
    ev_dir=$(ls "$LOOM_EVAL_RUN_DIR/reruns" | sort -V | tail -n 1)
    ev_seq="${ev_dir#attempt-}"
    ev_path="$LOOM_EVAL_RUN_DIR/reruns/$ev_dir/gate-rerun.json"
    ev_sha=$(shasum -a 256 <"$ev_path" | cut -d' ' -f1)
    ev_res=$(jq -r .result "$ev_path")
    jq -n -c \
        --slurpfile m "$m" \
        --argjson seq "$ev_seq" \
        --arg res "$ev_res" \
        --arg evsha "$ev_sha" '
        ($m[0]) as $m |
        {
            protocol: "loom-eval-verdict/v1",
            run_id: $m.run_id,
            manifest_sha256: $m.manifest_sha256,
            evaluation_type: $m.evaluation_type,
            artifact: ($m.files[] | select(.role == "artifact") | .path | sub("^inputs/artifact/"; "")),
            head_sha: $m.head_sha,
            base_sha: $m.base_sha,
            verdict: "PASS",
            round: 0,
            title: "Std Slice",
            authority: [],
            findings: [],
            required_changes: [],
            notes: ["verified cleanly"],
            rerun_attempt: {seq: $seq, result: $res, evidence_sha256: $evsha},
            local_review: []
        }' >"$LOOM_EVAL_OUTPUT"
else
    exit 1
fi
EOF
    chmod +x "$WORK/finder.sh" "$WORK/std-worker.sh"

    loom_run --profile standard --base "$BASE_SHA" --host direct --execute --loop --max-steps 8 \
        --eval-workspace on --finder-cmd "sh $WORK/finder.sh" --worker-cmd "sh $WORK/std-worker.sh" \
        --gate "test -f feat.txt" --json
    [ "$status" -eq 3 ]
    [ "$(jq -r '[.executionStatus,.decision.action,(.stepsExecuted | length),.stepsExecuted[0].action,.stepsExecuted[1].action,.stepsExecuted[2].action,.stepsExecuted[2].evalVerdict,.stepsExecuted[2].evalGateRerun,.stepsExecuted[2].hostEnvScrubbed] | join("|")' <<<"$output")" = "awaiting-landing-inputs|land|3|dispatch|local-review|dispatch|PASS|true|true" ]
    [ -f "$REPO/.docs/evaluations/std-review-findings.md" ]
    [ -f "$REPO/.docs/evaluations/std-eval.md" ]
    [ "$(sed -n 's/^Status: //p' "$REPO/.docs/slice-plans/std.md")" = "Ready to Publish" ]
}

@test "standard autopilot: local-review fails closed if any finder fails without assembling findings" {
    seed_initialized_repo
    mkdir -p "$REPO/plugins/loom/.claude-plugin"
    printf '{"name":"loom","version":"0.3.0"}\n' >"$REPO/plugins/loom/.claude-plugin/plugin.json"
    printf '# FailRv\n\nStatus: Implemented\n' >"$REPO/.docs/slice-plans/failrv.md"
    printf 'code change\n' >"$REPO/code.txt"
    commit_repo "implemented failrv"

    loom_run --profile standard --base "$BASE_SHA" --host direct --execute \
        --finder-cmd "exit 9" --gate "test -f code.txt" --json
    [ "$status" -eq 1 ]
    [ "$(jq -r '[.executionStatus,.stepsExecuted[0].action,.stepsExecuted[0].workerExit] | join("|")' <<<"$output")" = "local-review-failed|local-review|9" ]
    [ ! -e "$REPO/.docs/evaluations/failrv-review-findings.md" ]
}

@test "autopilot finalize: dispatches developer finalize pass on Landed slice to done" {
    seed_initialized_repo
    printf '# Fin\n\nStatus: Landed\n' >"$REPO/.docs/slice-plans/fin.md"
    commit_repo "landed fin"

    cat >"$WORK/fin-worker.sh" <<'EOF'
#!/bin/sh
set -e
[ "$LOOM_ROLE" = "developer" ]
[ "$LOOM_ACTION" = "finalize" ]
[ "$LOOM_VERIFY_INTEGRATED" = "1" ]
mkdir -p "$LOOM_REPO/.docs/slice-plans/archive"
printf '# Fin\n\nStatus: Archived\n' >"$LOOM_REPO/.docs/slice-plans/archive/fin.md"
rm -f "$LOOM_REPO/.docs/slice-plans/fin.md"
git -C "$LOOM_REPO" add -A
git -C "$LOOM_REPO" commit -q -m "finalize fin"
EOF
    chmod +x "$WORK/fin-worker.sh"

    loom_run --host direct --execute --loop --max-steps 4 --worker-cmd "sh $WORK/fin-worker.sh" --json
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.executionStatus,.decision.action,(.stepsExecuted | length),.stepsExecuted[0].action,.stepsExecuted[0].workerExit] | join("|")' <<<"$output")" = "done|done|1|finalize|0" ]
    [ ! -e "$REPO/.docs/slice-plans/fin.md" ]
    [ -f "$REPO/.docs/slice-plans/archive/fin.md" ]
}
