#!/usr/bin/env bash
# precompact-write-ahead-backstop.sh — shim delegating to the native Rust `loom hook precompact-write-ahead-backstop` subcommand.
set -u

_self_dir() {
    local src="${BASH_SOURCE[0]}" dir link i=0
    while [ -L "$src" ] && [ "$i" -lt 40 ]; do
        i=$((i + 1))
        case "$src" in
        */*) dir="${src%/*}" ;;
        *) dir="." ;;
        esac
        [ -n "$dir" ] || dir="/"
        dir=$(CDPATH='' cd -- "$dir" && pwd -P) || return 1
        link=$(readlink -- "$src") || return 1
        case "$link" in
        /*) src="$link" ;;
        *) src="$dir/$link" ;;
        esac
    done
    case "$src" in
    */*) dir="${src%/*}" ;;
    *) dir="." ;;
    esac
    [ -n "$dir" ] || dir="/"
    CDPATH='' cd -- "$dir" && pwd -P
}

_canon_file() {
    local p="$1" dir base link i=0
    case "$p" in
    */*)
        dir="${p%/*}"
        base="${p##*/}"
        ;;
    *)
        dir="."
        base="$p"
        ;;
    esac
    [ -n "$dir" ] || dir="/"
    dir=$(CDPATH='' cd -- "$dir" && pwd -P) || return 1
    p="$dir/$base"
    while [ -L "$p" ] && [ "$i" -lt 40 ]; do
        i=$((i + 1))
        link=$(readlink -- "$p") || return 1
        case "$link" in
        /*) p="$link" ;;
        *) p="${p%/*}/$link" ;;
        esac
        dir=$(CDPATH='' cd -- "${p%/*}" && pwd -P) || return 1
        p="$dir/${p##*/}"
    done
    [ -f "$p" ] && [ -x "$p" ] || return 1
    printf '%s\n' "$p"
}

_find_loom() {
    local shim_dir="$1" cand canon cdir rest entry magic
    for cand in \
        "${LOOM_BIN:-}" \
        "$shim_dir/../../../target/release/loom" \
        "$shim_dir/../../../target/debug/loom" \
        "${HOME:-}/.local/bin/loom" \
        "${HOME:-}/.cargo/bin/loom"; do
        [ -n "$cand" ] && [ -x "$cand" ] || continue
        canon=$(_canon_file "$cand" 2>/dev/null) || continue
        cdir="${canon%/*}"
        [ -n "$cdir" ] || cdir="/"
        [ "$cdir" = "$shim_dir" ] && continue
        magic=""
        IFS= read -r -n 2 magic <"$canon" 2>/dev/null || true
        case "$magic" in
        '#!'*) continue ;;
        esac
        printf '%s\n' "$canon"
        return 0
    done
    rest="${PATH:-}"
    while [ -n "$rest" ]; do
        case "$rest" in
        *:*)
            entry="${rest%%:*}"
            rest="${rest#*:}"
            ;;
        *)
            entry="$rest"
            rest=""
            ;;
        esac
        [ -n "$entry" ] || entry="."
        cand="$entry/loom"
        [ -x "$cand" ] || continue
        canon=$(_canon_file "$cand" 2>/dev/null) || continue
        cdir="${canon%/*}"
        [ -n "$cdir" ] || cdir="/"
        [ "$cdir" = "$shim_dir" ] && continue
        magic=""
        IFS= read -r -n 2 magic <"$canon" 2>/dev/null || true
        case "$magic" in
        '#!'*) continue ;;
        esac
        printf '%s\n' "$canon"
        return 0
    done
    return 1
}

_dir=$(_self_dir) || {
    printf 'Loom hook input invalid for pre-compact.\n' >&2
    exit 2
}
_bin=$(_find_loom "$_dir") || {
    printf 'Loom hook input invalid for pre-compact.\n' >&2
    exit 2
}
exec "$_bin" hook precompact-write-ahead-backstop "$@"
