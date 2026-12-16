#!/usr/bin/env bats

bats_require_minimum_version 1.5.0

REPOSITORY_ROOT="$(cd "$BATS_TEST_DIRNAME/../.." && pwd -P)"
PROFILE="$REPOSITORY_ROOT/plugins/loom/bin/loom-profile"
DOCS=(
    "$REPOSITORY_ROOT/plugins/loom/skills/loom-playbook/references/orchestration.md"
    "$REPOSITORY_ROOT/plugins/loom/skills/loom-run/SKILL.md"
)

setup() {
    TEST_PARENT="${TMPDIR:-/tmp}"
    ROOT="$(mktemp -d "$TEST_PARENT/loom-profile-test.XXXXXX")"
    mkdir -p "$ROOT/.loom"
}

teardown() {
    case "$ROOT" in
    "$TEST_PARENT"/loom-profile-test.*) rm -rf "$ROOT" ;;
    esac
}

# expect_json <selected> <source> <recommended> <reason>
expect_json() {
    [ "$output" = "{\"selected\":\"$1\",\"source\":\"$2\",\"recommended\":\"$3\",\"reason\":\"$4\"}" ]
}

@test "default selects standard with unspecified risk" {
    run "$PROFILE" resolve "$ROOT"
    [ "$status" -eq 0 ]
    expect_json standard default standard "risk unspecified"
}

@test "risk table recommends without changing selection" {
    local row risk rec
    for row in "low light" "normal standard" "high strict"; do
        risk=${row% *}
        rec=${row#* }
        run "$PROFILE" resolve "$ROOT" --risk "$risk"
        [ "$status" -eq 0 ]
        expect_json standard default "$rec" "$risk risk"
    done
}

@test "cli profiles select with source cli" {
    local p
    for p in light standard strict; do
        run "$PROFILE" resolve "$ROOT" --profile "$p" --risk high
        [ "$status" -eq 0 ]
        expect_json "$p" cli strict "high risk"
    done
}

@test "file profile is used when no flag" {
    local p
    for p in light standard strict; do
        printf '{"profile":"%s"}\n' "$p" >"$ROOT/.loom/profile.json"
        run "$PROFILE" resolve "$ROOT" --risk low
        [ "$status" -eq 0 ]
        expect_json "$p" file light "low risk"
    done
}

@test "cli overrides a valid file" {
    printf '{"profile":"strict"}' >"$ROOT/.loom/profile.json"
    run "$PROFILE" resolve "$ROOT" --profile light
    [ "$status" -eq 0 ]
    expect_json light cli standard "risk unspecified"
}

@test "output is deterministic" {
    printf '{"profile":"light"}' >"$ROOT/.loom/profile.json"
    run "$PROFILE" resolve "$ROOT" --risk high
    first=$output
    run "$PROFILE" resolve "$ROOT" --risk high
    [ "$output" = "$first" ]
}

@test "duplicate keys follow jq last-key-wins" {
    printf '{"profile":"light","profile":"strict"}' >"$ROOT/.loom/profile.json"
    run "$PROFILE" resolve "$ROOT"
    [ "$status" -eq 0 ]
    expect_json strict file standard "risk unspecified"
}

@test "invalid config exits 1, even when cli overrides" {
    local body
    for body in '{' '' '[]' '"light"' '{}' '{"profile":1}' '{"profile":null}' \
        '{"profile":"turbo"}' '{"profile":"light","extra":1}' '{"extra":"light"}' \
        '{"profile":"light"}{"profile":"light"}'; do
        printf '%s' "$body" >"$ROOT/.loom/profile.json"
        run --separate-stderr "$PROFILE" resolve "$ROOT"
        [ "$status" -eq 1 ]
        [ -z "$output" ]
        [ -n "$stderr" ]
        run "$PROFILE" resolve "$ROOT" --profile light
        [ "$status" -eq 1 ]
    done
}

@test "symlink and non-regular profile paths exit 1" {
    printf '{"profile":"light"}' >"$ROOT/real.json"
    ln -s "$ROOT/real.json" "$ROOT/.loom/profile.json"
    run "$PROFILE" resolve "$ROOT"
    [ "$status" -eq 1 ]
    rm "$ROOT/.loom/profile.json"
    mkdir "$ROOT/.loom/profile.json"
    run "$PROFILE" resolve "$ROOT"
    [ "$status" -eq 1 ]
}

@test "usage errors exit 2" {
    local args
    for args in "" "resolve" "bogus $ROOT" "resolve $ROOT --profile" "resolve $ROOT --risk" \
        "resolve $ROOT --profile turbo" "resolve $ROOT --risk extreme" \
        "resolve $ROOT --profile light --profile strict" \
        "resolve $ROOT --risk low --risk high" "resolve $ROOT --with-policy --with-policy" \
        "resolve $ROOT --unknown x" "resolve $ROOT extra" \
        "policy" "policy turbo" "policy light extra" \
        "check-light" "check-light $ROOT" "check-light $ROOT a" "check-light $ROOT a b extra"; do
        # shellcheck disable=SC2086
        run "$PROFILE" $args
        [ "$status" -eq 2 ]
    done
}

@test "missing repo directory exits 1" {
    run "$PROFILE" resolve "$ROOT/nope"
    [ "$status" -eq 1 ]
}

@test "policy subcommand returns exact stage contracts for light, standard, and strict" {
    run "$PROFILE" policy light
    [ "$status" -eq 0 ]
    [ "$(jq -r '.profile' <<<"$output")" = "light" ]
    [ "$(jq -r '[.stages.research,.stages.plan_eval,.stages.local_review,.stages.gate,.stages.code_eval,.stages.gate_rerun] | join(",")' <<<"$output")" = "skip,skip,skip,required,required,required" ]
    [ "$(jq -c '.constraints.disallowed_paths' <<<"$output")" = '[".docs/spec/",".docs/ADR/"]' ]
    [ "$(jq -r '.constraints.target_max_loc' <<<"$output")" = "150" ]
    [ "$(jq -r '.constraints.history_default' <<<"$output")" = "squash" ]

    run "$PROFILE" policy standard
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.stages.research,.stages.plan_eval,.stages.local_review,.stages.gate,.stages.code_eval,.stages.gate_rerun] | join(",")' <<<"$output")" = "optional,required,required,required,required,required" ]
    [ "$(jq -c '.stages.advisory_pauses' <<<"$output")" = "[]" ]

    run "$PROFILE" policy strict
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.stages.research,.stages.plan_eval,.stages.local_review,.stages.gate,.stages.code_eval,.stages.gate_rerun] | join(",")' <<<"$output")" = "recommended,required,required,required,required,required" ]
    [ "$(jq -c '.stages.advisory_pauses' <<<"$output")" = '["before-develop","before-publish"]' ]
}

@test "resolve --with-policy includes stages and constraints while preserving default resolve output" {
    run "$PROFILE" resolve "$ROOT" --profile light --risk low
    [ "$status" -eq 0 ]
    expect_json light cli light "low risk"

    run "$PROFILE" resolve "$ROOT" --profile light --risk low --with-policy
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.selected,.source,.recommended,.reason,.stages.plan_eval,.stages.local_review,.stages.code_eval,.constraints.target_max_loc] | join("|")' <<<"$output")" = "light|cli|light|low risk|skip|skip|required|150" ]
}

init_test_git() {
    git init -q -b main "$ROOT"
    git -C "$ROOT" config user.email test@example.com
    git -C "$ROOT" config user.name Test
    printf 'base\n' >"$ROOT/app.sh"
    git -C "$ROOT" add app.sh
    git -C "$ROOT" commit -q -m base
    BASE_SHA="$(git -C "$ROOT" rev-parse HEAD)"
}

@test "check-light accepts normal code diffs and reports advisory_over_budget above 150 LOC" {
    init_test_git
    printf 'fix1\nfix2\nfix3\nfix4\nfix5\n' >"$ROOT/fix.txt"
    git -C "$ROOT" add fix.txt
    git -C "$ROOT" commit -q -m "small fix"
    SMALL_SHA="$(git -C "$ROOT" rev-parse HEAD)"

    run "$PROFILE" check-light "$ROOT" "$BASE_SHA" "$SMALL_SHA"
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.eligible,.profile,.files_changed,.churn_loc,.target_max_loc,.advisory_over_budget] | join("|")' <<<"$output")" = "true|light|1|5|150|false" ]

    seq 1 160 >"$ROOT/big.txt"
    git -C "$ROOT" add big.txt
    git -C "$ROOT" commit -q -m "larger change"
    BIG_SHA="$(git -C "$ROOT" rev-parse HEAD)"

    run "$PROFILE" check-light "$ROOT" "$BASE_SHA" "$BIG_SHA"
    [ "$status" -eq 0 ]
    [ "$(jq -r '[.eligible,.files_changed,.churn_loc,.advisory_over_budget] | join("|")' <<<"$output")" = "true|2|165|true" ]
}

@test "check-light fails closed on diffs touching .docs/spec/ or .docs/ADR/" {
    init_test_git
    local p
    for p in ".docs/spec/foo.md" ".docs/ADR/0001-x.md" ".docs/adr/0002-y.md"; do
        mkdir -p "$ROOT/$(dirname "$p")"
        printf 'change\n' >"$ROOT/$p"
        git -C "$ROOT" add "$p"
        git -C "$ROOT" commit -q -m "touch $p"
        HEAD_SHA="$(git -C "$ROOT" rev-parse HEAD)"
        run --separate-stderr "$PROFILE" check-light "$ROOT" "$BASE_SHA" "$HEAD_SHA"
        [ "$status" -eq 1 ]
        [[ "$stderr" == *"disallowed"* ]]
        git -C "$ROOT" reset --hard -q "$BASE_SHA"
    done

    run "$PROFILE" check-light "$ROOT" "deadbeef" "$BASE_SHA"
    [ "$status" -eq 1 ]
}

@test "docs document differentiated workflow profiles and mandatory invariants" {
    local doc section flat
    for doc in "${DOCS[@]}"; do
        grep -Fxq '## Workflow Profiles' "$doc"
        section=$(awk '/^## /{on=($0=="## Workflow Profiles")} on' "$doc")
        flat=$(printf '%s\n' "$section" | tr '\n' ' ' | sed 's/  */ /g')
        for phrase in Light Standard Strict 'resume reads the recorded profile' \
            'invalid configuration stops dispatch' \
            'advisory human pauses before developer dispatch and publication' \
            'skipped: profile-light' \
            'loom-profile check-light' \
            'disallowed under Light' \
            'verified remote landing remain mandatory'; do
            printf '%s\n' "$flat" | grep -Fq "$phrase"
        done
    done
}
