#!/bin/bash
# One run of the browser test (crates/web/tests/e2e/app.test.mjs), as tools/ci.sh and tools/speed-vs-live.sh make
# them: in the engine POLYBIUS_E2E_ENGINE names (Chromium if not given), with the environment it is given, its output
# on this script's. tools/e2e-run.sh SECONDS: run from anywhere; ends as the run does (0: every step passed).
# - A time limit of its own, SECONDS: past it the run ends itself (POLYBIUS_E2E_RUN_S), saying "the run in <engine>
#   stopped answering after N min" and in which step, with all it started. Its waits for a quiet machine are not
#   counted (a busy machine is no stuck page): they have a budget of their own for the run, POLYBIUS_E2E_QUIET_S
#   (600 s if not given). Should node itself stop answering, the run is stopped from outside once both are past and
#   two minutes more, and this says so.
# - Nothing left behind: every process of the run (its server, its browsers, theirs, in whatever process group) carries
#   a mark of its own in its environment (POLYBIUS_E2E_RUN), and its temporary files go in a folder of their own
#   (TMPDIR). Once the run ends, however it ends, what still carries the mark is ended, saying how many, and the folder
#   removed. Stopped itself (Ctrl-C, its job ended), it stops the run first.
set -u
cd "$(dirname "$0")/.." || exit 2
LIMIT=${1:?tools/e2e-run.sh SECONDS}
QUIET=${POLYBIUS_E2E_QUIET_S:-600}
ENGINE=${POLYBIUS_E2E_ENGINE:-chromium}
MARK="$(date +%s%N)-$$"
SCRATCH=$(mktemp -d "${TMPDIR:-/tmp}/polybius-e2e-run.XXXXXX") || exit 2
export POLYBIUS_E2E_RUN="$MARK" POLYBIUS_E2E_RUN_S="$LIMIT" POLYBIUS_E2E_QUIET_S="$QUIET" TMPDIR="$SCRATCH"
OUTSIDE=$((LIMIT + QUIET + 120))
started=$SECONDS
# (timeout runs the run in a process group of its own: stopped, this script stops that whole group.)
timeout -k 30 "$OUTSIDE" node crates/web/tests/e2e/app.test.mjs &
run=$!
stopped=""
trap 'stopped=1; kill -TERM -- "-$run" "$run" 2>/dev/null' INT TERM HUP
wait "$run"
code=$?
# (A signal ends `wait` early: wait on until the run has ended.)
while kill -0 "$run" 2>/dev/null; do
	wait "$run"
	code=$?
done
trap - INT TERM HUP
took=$((SECONDS - started))
if [ "$code" -eq 124 ] || { [ "$code" -eq 137 ] && [ "$took" -ge "$OUTSIDE" ]; }; then
	echo "FAIL the run in $ENGINE stopped answering after $((took / 60)) min, node itself answering nothing: stopped from outside"
elif [ "$code" -eq 137 ] && [ -z "$stopped" ]; then
	echo "FAIL the run in $ENGINE was killed after $took s (signal 9, from no time limit: the system short of memory?)"
fi
# What the run left behind, wherever: ended. (The mark taken out of this script's own environment first: the commands
# that look carry none.)
unset POLYBIUS_E2E_RUN
left=0
for environ in /proc/[0-9]*/environ; do
	[ -r "$environ" ] || continue
	if tr '\0' '\n' 2>/dev/null <"$environ" | grep -qxF "POLYBIUS_E2E_RUN=$MARK"; then
		pid=${environ#/proc/}
		kill -KILL "${pid%/environ}" 2>/dev/null && left=$((left + 1))
	fi
done
[ "$left" -gt 0 ] && echo "($left processes of the run were still there once it ended: ended.)"
rm -rf "$SCRATCH"
[ -n "$stopped" ] && exit 130
exit "$code"
