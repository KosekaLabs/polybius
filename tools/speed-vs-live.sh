#!/bin/bash
# Speed against the live version: the browser test's speed steps (a key typed, the caret moved, a conversation
# scrolled, a letter erased; a message, a pill and a button hovered, a toggle pressed, views opened, the controls'
# reactions) run on this commit's build and on the live version's, in turns, on the same machine at the same time, so
# a busy machine weighs on both alike. Each step says its medians on a line of its own (`speed: name=ms name=ms…`).
# The steps run in their comparing mode (POLYBIUS_E2E_COMPARE): each measures once a round on both builds alike,
# holding no budget, and each build's measure is the median of its rounds' (ROUNDS, 3 if not given). Fails when this
# commit is noticeably slower on any measure: a median more than SLOWER percent (20 if not given) above the live one's,
# and by more than its slack: SLACK ms (17, a frame) for the reactions, timed in the page from frame to frame, so
# moving by frames; KEY_SLACK ms (5) for the keys and the scroll, timed by the millisecond. Every measure must come
# from every round of both builds (both run this commit's steps): one missing means a run broke, and fails, unless it
# is new in this commit and named in SPEED_NEW (`SPEED_NEW="hover-x view-y"`: the live version cannot show it yet). In the engine
# POLYBIUS_E2E_ENGINE names (Chromium if not given): tools/ci.sh runs it in all three.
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
SLACK=${SLACK:-17}
KEY_SLACK=${KEY_SLACK:-5}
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
echo "live: $LIVE; this: $(git rev-parse HEAD) (medians of $ROUNDS rounds)"

# One comparison at a time, whichever worktree's CI runs it: two at once would disturb each other's timings, and
# rebuild the live version under each other (held until this script ends).
mkdir -p "$CI/live"
exec 9>"$CI/live/.lock"
flock 9

# The live version's build, once per commit: its server and its web client, as tools/ci.sh builds them.
TREE="$CI/live/tree"
BUILT="$CI/live/built-$LIVE"
if [ ! -f "$BUILT" ]; then
	rm -f "$CI"/live/built-*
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

# The steps that measure, and those they build on.
ONLY='^(the first account|a channel is made|the app stays quick|the app reacts quickly)'

# One round of the speed steps on a build, in their comparing mode: each measure it said, as words `name=ms` on one
# line, in the order the steps said them. A run that failed says why, in this step's log.
measure() { # measure SERVER WEB
	local out code
	out=$(POLYBIUS_E2E_COMPARE=1 POLYBIUS_E2E_ONLY="$ONLY" POLYBIUS_SERVER="$1" POLYBIUS_WEB="$2" node "$REPO/crates/web/tests/e2e/app.test.mjs" 2>&1)
	code=$?
	if [ "$code" -ne 0 ]; then
		echo "the run on $1 failed ($code): it ended so:" >&2
		grep -vE '^\s*$' <<<"$out" | tail -n 15 | sed 's/^/    /' >&2
	fi
	grep -oE 'speed: .*' <<<"$out" | sed 's/^speed: //' | tr ' ' '\n' | grep -E '^[a-z-]+=[0-9]+$' | tr '\n' ' ' | sed 's/ $//'
	echo
}

# Each build's measures over the rounds (`THIS`, `THEN`: name → the times, one a round), and the order this commit
# says them in.
declare -A THIS THEN
NAMES=()
keep() { # keep THIS|THEN "name=ms …"
	local -n into=$1
	local word name
	for word in $2; do
		name=${word%%=*}
		if [ "$1" = THIS ] && [ -z "${THIS[$name]:-}" ]; then NAMES+=("$name"); fi
		into[$name]="${into[$name]:-} ${word#*=}"
	done
}
# The median of the times given.
middle() { tr ' ' '\n' <<<"$1" | grep -E '^[0-9]+$' | sort -n | awk '{ t[NR] = $1 } END { print t[int((NR + 1) / 2)] }'; }
count() { set -- $1; echo $#; }

# (Each round's order the other way round from the last's: neither build always runs first.)
for round in $(seq 1 "$ROUNDS"); do
	if [ $((round % 2)) -eq 1 ]; then
		live=$(measure "$CI/live/target/debug/polybius" "$TREE/crates/web/dist")
		this=$(measure "$THIS_SERVER" "$REPO/crates/web/dist")
	else
		this=$(measure "$THIS_SERVER" "$REPO/crates/web/dist")
		live=$(measure "$CI/live/target/debug/polybius" "$TREE/crates/web/dist")
	fi
	echo "round $round: live ${live:-none}; this ${this:-none} (ms)"
	keep THEN "$live"
	keep THIS "$this"
done

slow=()
broke=()
said=()
for name in "${NAMES[@]}" $(for name in "${!THEN[@]}"; do [ -z "${THIS[$name]:-}" ] && echo "$name"; done); do
	now=${THIS[$name]:-}
	then=${THEN[$name]:-}
	if [ "$(count "$now")" -ne "$ROUNDS" ]; then
		broke+=("$name on this commit ($(count "$now") of $ROUNDS rounds)")
		continue
	fi
	ms=$(middle "$now")
	if [ -z "$then" ] && [[ " ${SPEED_NEW:-} " == *" $name "* ]]; then
		said+=("$name $ms ms (new: the live version cannot show it)")
		continue
	fi
	if [ "$(count "$then")" -ne "$ROUNDS" ]; then
		broke+=("$name on the live version ($(count "$then") of $ROUNDS rounds)")
		continue
	fi
	was=$(middle "$then")
	said+=("$name $ms ms (live $was)")
	limit=$((was * (100 + SLOWER) / 100))
	case $name in typing | caret | scroll | erasing) slack=$KEY_SLACK ;; *) slack=$SLACK ;; esac
	if [ "$ms" -gt "$limit" ] && [ "$((ms - was))" -gt "$slack" ]; then slow+=("$name $ms ms against $was"); fi
done
[ ${#said[@]} -gt 0 ] && echo "measured: $(IFS=';'; echo "${said[*]}" | sed 's/;/, /g')"
if [ ${#NAMES[@]} -eq 0 ]; then
	echo "Not measured: the speed steps did not run on this commit."
	exit 1
fi
if [ ${#broke[@]} -gt 0 ]; then
	echo "Not measured in every round, so a run broke (a measure new in this commit goes in SPEED_NEW): $(IFS=';'; echo "${broke[*]}" | sed 's/;/; /g')"
	exit 1
fi
if [ ${#slow[@]} -gt 0 ]; then
	printf 'Slower than the live version by more than %s %%: %s\n' "$SLOWER" "$(IFS=';'; echo "${slow[*]}" | sed 's/;/; /g')"
	exit 1
fi
echo "Not slower than the live version."
