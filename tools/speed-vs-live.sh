#!/bin/bash
# Speed against the live version: the browser test's speed step (a key typed, the caret moved, a conversation
# scrolled, a letter erased) run on this commit's build and on the live version's, in turns, on the same machine at
# the same time, so a busy machine weighs on both alike. Fails when this commit is noticeably slower: a median more
# than SLOWER percent (20 if not given) above the live one's, and by more than SLACK ms (5), on any of the four (a
# letter erased only when the live version measures it too: older ones do not). In the engine POLYBIUS_E2E_ENGINE names
# (Chromium if not given): tools/ci.sh runs it in all three.
# tools/speed-vs-live.sh: run from anywhere, after this commit's server and web builds (as tools/ci.sh makes them).
# The live version is POLYBIUS_LIVE_COMMIT, else the commit the live program says it runs (`$POLYBIUS_LIVE --version`:
# the installed program by default), built once in a worktree of its own under $CI_LOGS/live (kept for the next
# round) with the same commands, gently, as tools/ci.sh builds: at the lowest priority, two jobs at a time
# (CARGO_BUILD_JOBS, unless given).
set -u
cd "$(dirname "$0")/.." || exit 2
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
renice -n 19 -p $$ >/dev/null
REPO=$PWD
# This commit's server, as tools/ci.sh built it (wherever cargo put it).
THIS_SERVER=${POLYBIUS_SERVER:-${CARGO_TARGET_DIR:-$REPO/target}/debug/polybius}
SLOWER=${SLOWER:-20}
SLACK=${SLACK:-5}
ROUNDS=${ROUNDS:-3}
CI=${CI_LOGS:-$HOME/tmp/ci}
# (The live commit as given, `POLYBIUS_LIVE_COMMIT`; else as the live program says it.)
LIVE=${POLYBIUS_LIVE_COMMIT:-}
if [ -z "$LIVE" ]; then
	LIVE_PROGRAM=${POLYBIUS_LIVE:-}
	# (In an agent's container the installed program is mounted at /opt/polybius/polybius; on a server, `polybius`.)
	[ -z "$LIVE_PROGRAM" ] && [ -x /opt/polybius/polybius ] && LIVE_PROGRAM=/opt/polybius/polybius
	[ -z "$LIVE_PROGRAM" ] && LIVE_PROGRAM=$(command -v polybius 2>/dev/null)
	if [ -z "$LIVE_PROGRAM" ]; then
		echo "No live version to compare with: name its commit (POLYBIUS_LIVE_COMMIT) or its program (POLYBIUS_LIVE)."
		exit 1
	fi
	LIVE=$("$LIVE_PROGRAM" --version 2>/dev/null | grep -oE 'commit [0-9a-f]{7,40}' | cut -d' ' -f2)
fi
if [ -z "$LIVE" ] || ! git cat-file -e "$LIVE^{commit}" 2>/dev/null; then
	echo "The live version names no commit of this repository: ${LIVE:-none}."
	exit 1
fi
echo "live: $LIVE; this: $(git rev-parse HEAD)"

# The live version's build, once per commit: its server and its web client, as tools/ci.sh builds them.
TREE="$CI/live/tree"
BUILT="$CI/live/built-$LIVE"
if [ ! -f "$BUILT" ]; then
	rm -f "$CI"/live/built-*
	mkdir -p "$CI/live"
	git worktree remove --force "$TREE" 2>/dev/null
	rm -rf "$TREE"
	git worktree prune
	git worktree add --detach "$TREE" "$LIVE" >/dev/null || exit 1
	# (A target folder of its own, kept between rounds, so that each live version builds only what changed.)
	(cd "$TREE" && CARGO_TARGET_DIR="$CI/live/target" cargo build -p polybius-server) ||
		{ echo "The live version's server did not build."; exit 1; }
	(cd "$TREE/crates/web" && CARGO_TARGET_DIR="$CI/live/target" trunk build) ||
		{ echo "The live version's web client did not build."; exit 1; }
	touch "$BUILT"
fi

# One round of the speed step on a build: its four medians, as "typing caret scroll erasing" (erasing 99999 when the
# build does not measure it).
measure() { # measure SERVER WEB
	local out
	out=$(POLYBIUS_E2E_ONLY='^(the first account|a channel is made|the app stays quick)' POLYBIUS_SERVER="$1" POLYBIUS_WEB="$2" \
		node "$REPO/crates/web/tests/e2e/app.test.mjs" 2>&1)
	# (A run that measured nothing says why, in this step's log, rather than only "none".)
	if ! grep -qE 'speed: typing=' <<<"$out"; then
		echo "no measure from $1: its run ended so:" >&2
		grep -vE '^\s*$' <<<"$out" | tail -n 15 | sed 's/^/    /' >&2
	fi
	# (The best of its attempts: a slow moment of a busy machine is measured again, as the step itself does.)
	echo "$out" | grep -oE 'speed: typing=[0-9]+ caret=[0-9]+ scroll=[0-9]+( erasing=[0-9]+)?' | tr -c '0-9\n' ' ' |
		awk '{ if (NF < 4) $4 = 99999; for (i = 1; i <= 4; i++) if (NR == 1 || $i < m[i]) m[i] = $i }
			END { if (NR) print m[1], m[2], m[3], m[4] }'
}

best() { # best "a b c d" "a b c d": the lower of each
	read -r a1 b1 c1 d1 <<<"$1"
	read -r a2 b2 c2 d2 <<<"$2"
	echo "$((a1 < a2 ? a1 : a2)) $((b1 < b2 ? b1 : b2)) $((c1 < c2 ? c1 : c2)) $((d1 < d2 ? d1 : d2))"
}

THIS="99999 99999 99999 99999"
THEN="99999 99999 99999 99999"
for round in $(seq 1 "$ROUNDS"); do
	live=$(measure "$CI/live/target/debug/polybius" "$TREE/crates/web/dist")
	this=$(measure "$THIS_SERVER" "$REPO/crates/web/dist")
	echo "round $round: live ${live:-none}, this ${this:-none} (typing caret scroll erasing, ms)"
	[ -n "$live" ] && THEN=$(best "$THEN" "$live")
	[ -n "$this" ] && THIS=$(best "$THIS" "$this")
done
if [[ "$THEN" == 99999* || "$THIS" == 99999* ]]; then
	[[ "$THEN" == 99999* ]] && echo "Not measured: the speed step did not run on the live version."
	[[ "$THIS" == 99999* ]] && echo "Not measured: the speed step did not run on this commit."
	exit 1
fi

read -r lt lc ls le <<<"$THEN"
read -r tt tc ts te <<<"$THIS"
if [ "$te" -eq 99999 ]; then
	echo "Not measured: this commit's speed step did not say how long a letter erased takes."
	exit 1
fi
slow=()
check() { # check NAME LIVE THIS
	local limit=$(($2 * (100 + SLOWER) / 100))
	if [ "$3" -gt "$limit" ] && [ "$(($3 - $2))" -gt "$SLACK" ]; then slow+=("$1 $3 ms against $2"); fi
}
check "a key typed" "$lt" "$tt"
check "the caret moved" "$lc" "$tc"
check "a scroll" "$ls" "$ts"
if [ "$le" -eq 99999 ]; then
	erased="a letter erased $te ms (the live version does not measure it)"
else
	check "a letter erased" "$le" "$te"
	erased="a letter erased $te ms (live $le)"
fi
echo "measured: a key typed $tt ms (live $lt), the caret moved $tc ms (live $lc), a scroll $ts ms (live $ls), $erased"
if [ ${#slow[@]} -gt 0 ]; then
	printf 'Slower than the live version by more than %s %%: %s\n' "$SLOWER" "$(IFS=';'; echo "${slow[*]}")"
	exit 1
fi
echo "Not slower than the live version."
