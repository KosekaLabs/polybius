#!/bin/sh
# The agent's build slot: cargo, trunk and npm come here first (this folder is on the PATH before the real ones).
# What builds takes the slot, a lock every container shares, so only one build runs at a time; everything else (what
# runs, serves or watches) runs outside it, as it is.
#
# POLYBIUS_TOOLS is this folder, POLYBIUS_BUILD_LOCK the lock and POLYBIUS_WORK the folder of the copies (the agent's
# working folder). In a resident session, POLYBIUS_SESSION is the session's name.

name=${0##*/}

# This folder leaves the PATH, wherever it is in it, so the real program is found, never this one again.
set -f
kept=
IFS=:
for folder in $PATH; do
    [ "$folder" = "${POLYBIUS_TOOLS:-}" ] && continue
    kept=${kept:+$kept:}$folder
done
unset IFS
set +f
PATH=$kept
export PATH
real=$(command -v "$name") || {
    echo "$name: not found" >&2
    exit 127
}
if [ "$real" -ef "$0" ]; then
    echo "$name: only the build slot is on the PATH" >&2
    exit 127
fi

# The subcommand, past the leading options; and the tree, from `-C` or `--manifest-path` if given.
tree=$PWD
command=
expect=
for argument in "$@"; do
    case "$expect" in
        dir) tree=$argument ;;
        manifest) tree=$(dirname -- "$argument") ;;
    esac
    if [ -n "$expect" ]; then
        expect=
        continue
    fi
    case "$argument" in
        -C) expect=dir ;;
        --manifest-path) expect=manifest ;;
        --manifest-path=*) tree=$(dirname -- "${argument#--manifest-path=}") ;;
        --config | --color | -Z | --prefix | --workspace-root) expect=other ;;
        -* | +*) ;;
        *)
            if [ -z "$command" ]; then
                command=$argument
            elif [ "$command" = run ] || [ "$command" = run-script ]; then
                command="$command $argument"
                break
            else
                break
            fi
            ;;
    esac
done

case "$tree" in
    /*) ;;
    *) tree=$PWD/$tree ;;
esac

# The build cache is shared by the sessions, at the same path in each; its marker says which session built there
# last. The copy whose cache it is, if any: in `root`.
cache() {
    [ -n "${POLYBIUS_SESSION:-}" ] && [ -n "${POLYBIUS_WORK:-}" ] || return 1
    case "$tree/" in
        "$POLYBIUS_WORK"/*/*) ;;
        *) return 1 ;;
    esac
    rest=${tree#"$POLYBIUS_WORK"/}
    root=$POLYBIUS_WORK/${rest%%/*}
    [ -d "$root/target" ]
}

# In the slot: when another session built there last, this tree's files are made newer than what it built, so cargo
# builds them again rather than take the other's; the cache is this session's then.
fresh() {
    cache || return 0
    [ "$(cat "$root/target/.polybius-session" 2>/dev/null)" = "$POLYBIUS_SESSION" ] && return 0
    (cd "$root" && git ls-files -z 2>/dev/null | xargs -0 -r touch -c -- 2>/dev/null)
    { printf '%s\n' "$POLYBIUS_SESSION" >"$root/target/.polybius-session"; } 2>/dev/null
    return 0
}

# What takes the slot.
slotted=
case "$name $command" in
    "cargo build" | "cargo b" | "cargo check" | "cargo c" | "cargo clippy" | "cargo test" | "cargo t") slotted=1 ;;
    "cargo doc" | "cargo d" | "cargo bench" | "cargo install") slotted=1 ;;
    "trunk build") slotted=1 ;;
    "npm install" | "npm i" | "npm ci" | "npm test" | "npm t") slotted=1 ;;
    "npm run build" | "npm run check" | "npm run-script build" | "npm run-script check") slotted=1 ;;
esac

case "${POLYBIUS_BUILD_SLOT:-}" in
    # In the slot now (taken just below).
    taken)
        [ "$name" = npm ] || fresh
        POLYBIUS_BUILD_SLOT=held exec "$real" "$@"
        ;;
    # Run by a build that holds the slot already.
    ?*) exec "$real" "$@" ;;
esac
# Not a build, or no slot: as it is. What builds outside the slot (`cargo run`, `trunk serve`) makes the cache no
# session's, so the next build in the slot takes nothing for granted.
if [ -z "$slotted" ] || [ -z "${POLYBIUS_BUILD_LOCK:-}" ]; then
    if [ "$name" != npm ] && cache; then
        rm -f -- "$root/target/.polybius-session"
    fi
    exec "$real" "$@"
fi
# The lock is the slot's alone (`-o`: what the build leaves running does not keep it), waited for an hour at most.
POLYBIUS_BUILD_SLOT=taken flock -o -w 3600 -E 75 "$POLYBIUS_BUILD_LOCK" "$0" "$@"
status=$?
if [ "$status" = 75 ]; then
    echo "$name: the build slot stayed taken by another build for an hour; try again later." >&2
fi
exit "$status"
