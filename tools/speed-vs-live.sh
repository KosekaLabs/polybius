#!/bin/bash
# Speed against the live version: the browser test's speed steps (a key typed, the caret moved, a conversation
# scrolled, a letter erased; a message, a pill and a button hovered, a toggle pressed, views opened, the controls'
# reactions) run on this commit's build and on the live version's, in turns, one after the other on the same machine,
# so a busy machine weighs on both alike. Each step says its medians on a line of its own (`speed: name=ms name=ms…`).
# The steps run in their comparing mode (POLYBIUS_E2E_COMPARE): each measures once a round on both builds alike,
# holding no budget, and each build's measure is the median of its rounds' (ROUNDS, 3 if not given). Fails when this
# commit is noticeably slower on any measure: a median more than SLOWER percent (20 if not given) above the live one's,
# and by more than SLACK ms (17, a frame): every measure, the reactions, the keys and the scroll alike, is timed in the
# page from the event to the frame after the one that drew its change, so moves by frames. Every measure must come
# from every round of both builds (both run this commit's steps): one missing means a run broke, and fails, unless it
# is new in this commit and named in SPEED_NEW (`SPEED_NEW="hover-x view-y"`: the live version cannot show it yet). In the engine
# POLYBIUS_E2E_ENGINE names (Chromium if not given): tools/ci.sh runs it in all three. POLYBIUS_E2E_MEASURES
# (`record-button,menu`) narrows a comparison to some reactions, to look into one (the keys are always measured).
# Each run goes through tools/e2e-run.sh, with a time limit of its own, SPEED_RUN_TIMEOUT seconds (600 if not given;
# a run takes a minute or two): one still going past it ends, saying so, with all it started. A run that fails or
# stops so counts for nothing, whatever it measured before, and the comparison ends there, failing: the rounds it
# would have needed can no longer be whole. Each run's whole output is kept in SPEED_LOGS/<engine>/ (the engine's
# last comparison's; $CI_LOGS/live/runs if not given: tools/ci.sh keeps them with its own logs). Before the first
# round, each build runs once untimed, so that neither takes the machine's cold start; one that fails there fails the
# comparison at once.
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
ROUNDS=${ROUNDS:-3}
SPEED_RUN_TIMEOUT=${SPEED_RUN_TIMEOUT:-600}
CI=${CI_LOGS:-$HOME/tmp/ci}
ENGINE=${POLYBIUS_E2E_ENGINE:-chromium}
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
# rebuild the live version under each other (held until this script ends). Another one under way is waited for, as
# long as it goes on (its runs have their time limits), saying which it is every few minutes; its process is kept
# beside the lock (`.holder`), the lock's own file being emptied by whoever opens it.
mkdir -p "$CI/live"
exec 9>"$CI/live/.lock"
until flock -w 300 9; do
	echo "waiting for the comparison under way (process $(cat "$CI/live/.holder" 2>/dev/null || echo "unknown")) to end"
done
echo $$ >"$CI/live/.holder"
RUNS="${SPEED_LOGS:-$CI/live/runs}/$ENGINE"
rm -rf "$RUNS" && mkdir -p "$RUNS"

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
# line in MEASURED, in the order the steps said them; empty if the run failed or stopped answering (it says why, in this
# step's log, as tools/e2e-run.sh said it). Its whole output goes to its own file in $RUNS (`NAME`), as it comes. (The
# lock's descriptor is not passed down: a server left behind never holds it. Stopped itself, this script forwards TERM
# to the running e2e-run.sh so its run and children end cleanly.)
MEASURED=""
child=""
stopped=""
trap 'stopped=1; [ -n "$child" ] && kill -TERM "$child" 2>/dev/null' INT TERM HUP
measure() { # measure NAME SERVER WEB -> MEASURED
	local log="$RUNS/$1.log" code attempt
	MEASURED=""
	for attempt in 1 2; do
		[ -n "$stopped" ] && return
		POLYBIUS_E2E_COMPARE=1 POLYBIUS_E2E_ONLY="$ONLY" POLYBIUS_SERVER="$2" POLYBIUS_WEB="$3" \
			"$REPO/tools/e2e-run.sh" "$SPEED_RUN_TIMEOUT" >"$log" 2>&1 9>&- &
		child=$!
		wait "$child"
		code=$?
		while kill -0 "$child" 2>/dev/null; do
			wait "$child"
			code=$?
		done
		child=""
		[ -n "$stopped" ] && return
		if [ "$code" -eq 0 ]; then
			MEASURED=$(grep -oE 'speed: .*' "$log" | sed 's/^speed: //' | tr ' ' '\n' | grep -E '^[a-z-]+=[0-9]+$' | tr '\n' ' ' | sed 's/ $//')
			return
		fi
		echo "the run $1 (attempt $attempt) in $ENGINE on $2 failed ($code); it ended so ($log):" >&2
		grep -vE '^\s*$' "$log" | tail -n 15 | sed 's/^/    /' >&2
	done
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

# (Each build once, untimed: neither takes the machine's cold start, its files read for the first time. One that fails
# there would fail its rounds too: not compared.)
measure warm-live "$CI/live/target/debug/polybius" "$TREE/crates/web/dist"
[ -n "$stopped" ] && exit 130
warm_live=$MEASURED
warm_this=""
if [ -n "$warm_live" ]; then
	measure warm-this "$THIS_SERVER" "$REPO/crates/web/dist"
	[ -n "$stopped" ] && exit 130
	warm_this=$MEASURED
fi
if [ -z "$warm_live" ] || [ -z "$warm_this" ]; then
	echo "Not compared: an untimed run failed (above)."
	exit 1
fi
# (Each round's order the other way round from the last's: neither build always runs first.)
for round in $(seq 1 "$ROUNDS"); do
	if [ $((round % 2)) -eq 1 ]; then
		measure "$round-live" "$CI/live/target/debug/polybius" "$TREE/crates/web/dist"
		[ -n "$stopped" ] && exit 130
		live=$MEASURED
		measure "$round-this" "$THIS_SERVER" "$REPO/crates/web/dist"
		[ -n "$stopped" ] && exit 130
		this=$MEASURED
	else
		measure "$round-this" "$THIS_SERVER" "$REPO/crates/web/dist"
		[ -n "$stopped" ] && exit 130
		this=$MEASURED
		measure "$round-live" "$CI/live/target/debug/polybius" "$TREE/crates/web/dist"
		[ -n "$stopped" ] && exit 130
		live=$MEASURED
	fi
	echo "round $round: live ${live:-none}; this ${this:-none} (ms)"
	keep THEN "$live"
	keep THIS "$this"
	# (A run broken: its measures can no longer come from every round, so the rounds after would be time lost.)
	if [ -z "$live" ] || [ -z "$this" ]; then
		echo "Round $round broke (above): no more rounds."
		break
	fi
done
trap - INT TERM HUP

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
	if [ "$ms" -gt "$limit" ] && [ "$((ms - was))" -gt "$SLACK" ]; then slow+=("$name $ms ms against $was"); fi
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
