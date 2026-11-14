#!/bin/sh
# The build slot of the agent's resident sessions: cargo, trunk and npm come here first (this folder is first on the
# PATH), take the slot, a lock every session shares, then run as usual, so only one build runs at a time. What serves
# or watches runs outside the slot, which it would hold as long as it runs: `cargo run` builds in it, then runs outside.
#
# POLYBIUS_TOOLS is this folder, POLYBIUS_BUILD_LOCK the lock, POLYBIUS_WORK the folder of the copies and
# POLYBIUS_SESSION the session's name.

name=${0##*/}
PATH=${PATH#"${POLYBIUS_TOOLS:-}":}
export PATH

# The build cache is shared by every session, at the same path in each. When another session built there last, this
# tree's files are made newer than what it built, so cargo builds them again rather than take the other's.
fresh() {
    case "$PWD/" in
        "$POLYBIUS_WORK"/*/*) ;;
        *) return 0 ;;
    esac
    rest=${PWD#"$POLYBIUS_WORK"/}
    tree=$POLYBIUS_WORK/${rest%%/*}
    [ -d "$tree/target" ] || return 0
    [ "$(cat "$tree/target/.polybius-session" 2>/dev/null)" = "$POLYBIUS_SESSION" ] && return 0
    git -C "$tree" ls-files -z 2>/dev/null | xargs -0 -r touch -c -- 2>/dev/null
    { printf '%s\n' "$POLYBIUS_SESSION" >"$tree/target/.polybius-session"; } 2>/dev/null
    return 0
}

case "${POLYBIUS_BUILD_SLOT:-}" in
    # In the slot now (taken just below).
    taken)
        fresh
        POLYBIUS_BUILD_SLOT=held exec "$name" "$@"
        ;;
    # Run by a build that holds the slot already.
    ?*) exec "$name" "$@" ;;
esac
[ -n "${POLYBIUS_BUILD_LOCK:-}" ] || exec "$name" "$@"

# Runs this program with these arguments in the slot.
slot() {
    POLYBIUS_BUILD_SLOT=taken flock "$POLYBIUS_BUILD_LOCK" "$0" "$@"
}

case "$name ${1:-}" in
    "cargo run")
        shift
        built=
        for argument in "$@"; do
            [ "$argument" = -- ] && break
            built="$built '$(printf '%s' "$argument" | sed "s/'/'\\\\''/g")'"
        done
        eval "slot build $built" || exit
        exec cargo run "$@"
        ;;
    "trunk build") ;;
    "trunk "*) exec trunk "$@" ;;
    "npm start") exec npm "$@" ;;
    "npm run" | "npm run-script")
        case "${2:-}" in
            dev | serve | start | preview | watch*) exec npm "$@" ;;
        esac
        ;;
esac
slot "$@"
