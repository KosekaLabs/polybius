#!/bin/bash
# Speed against the live version: the browser test's speed steps (a key typed, the caret moved, a conversation
# scrolled, a letter erased; a message, a pill and a button hovered, a toggle pressed, views opened, the controls'
# reactions) run on this commit's build and on the live version's, in turns, on the same machine at the same time, so
# a busy machine weighs on both alike. Each step says its medians on a line of its own (`speed: name=ms name=ms…`).
# Fails when this commit is noticeably slower on any measure the live version takes too: a median more than SLOWER
# percent (20 if not given) above the live one's, and by more than SLACK ms (5). A measure the live version does not
# take yet is said, not compared; one this commit no longer takes fails. In the engine POLYBIUS_E2E_ENGINE names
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

# The steps that measure, and those they build on.
ONLY='^(the first account|a channel is made|the app stays quick|the app reacts quickly)'

# One round of the speed steps on a build: the best (lowest) median of each measure its attempts said, as words
# `name=ms` on one line, in the order the steps said them.
measure() { # measure SERVER WEB
	local out
	out=$(POLYBIUS_E2E_ONLY="$ONLY" POLYBIUS_SERVER="$1" POLYBIUS_WEB="$2" node "$REPO/crates/web/tests/e2e/app.test.mjs" 2>&1)
	# (A run that measured nothing says why, in this step's log, rather than only "none".)
	if ! grep -qE 'speed: [a-z-]+=' <<<"$out"; then
		echo "no measure from $1: its run ended so:" >&2
		grep -vE '^\s*$' <<<"$out" | tail -n 15 | sed 's/^/    /' >&2
	fi
	grep -oE 'speed: .*' <<<"$out" | sed 's/^speed: //' | tr ' ' '\n' | grep -E '^[a-z-]+=[0-9]+$' |
		awk -F= '{ if (!($1 in best)) { order[++n] = $1; best[$1] = $2 } else if ($2 < best[$1]) best[$1] = $2 }
			END { for (i = 1; i <= n; i++) printf "%s%s=%s", (i > 1 ? " " : ""), order[i], best[order[i]]; print "" }'
}

# Each build's best median of each measure over the rounds (`THIS`, `THEN`), and the order this commit says them in.
declare -A THIS THEN
NAMES=()
keep() { # keep THIS|THEN "name=ms …"
	local -n into=$1
	local word name ms
	for word in $2; do
		name=${word%%=*}
		ms=${word#*=}
		if [ "$1" = THIS ] && [ -z "${THIS[$name]:-}" ]; then NAMES+=("$name"); fi
		if [ -z "${into[$name]:-}" ] || [ "$ms" -lt "${into[$name]}" ]; then into[$name]=$ms; fi
	done
}

for round in $(seq 1 "$ROUNDS"); do
	live=$(measure "$CI/live/target/debug/polybius" "$TREE/crates/web/dist")
	this=$(measure "$THIS_SERVER" "$REPO/crates/web/dist")
	echo "round $round: live ${live:-none}; this ${this:-none} (ms)"
	keep THEN "$live"
	keep THIS "$this"
done
if [ ${#THEN[@]} -eq 0 ] || [ ${#THIS[@]} -eq 0 ]; then
	[ ${#THEN[@]} -eq 0 ] && echo "Not measured: the speed steps did not run on the live version."
	[ ${#THIS[@]} -eq 0 ] && echo "Not measured: the speed steps did not run on this commit."
	exit 1
fi

slow=()
gone=()
said=()
for name in "${NAMES[@]}"; do
	ms=${THIS[$name]}
	if [ -z "${THEN[$name]:-}" ]; then
		said+=("$name $ms ms (the live version does not measure it)")
		continue
	fi
	was=${THEN[$name]}
	said+=("$name $ms ms (live $was)")
	limit=$((was * (100 + SLOWER) / 100))
	if [ "$ms" -gt "$limit" ] && [ "$((ms - was))" -gt "$SLACK" ]; then slow+=("$name $ms ms against $was"); fi
done
for name in "${!THEN[@]}"; do
	[ -z "${THIS[$name]:-}" ] && gone+=("$name")
done
echo "measured: $(IFS=';'; echo "${said[*]}" | sed 's/;/, /g')"
if [ ${#gone[@]} -gt 0 ]; then
	echo "Not measured on this commit, though the live version measures it: ${gone[*]}"
	exit 1
fi
if [ ${#slow[@]} -gt 0 ]; then
	printf 'Slower than the live version by more than %s %%: %s\n' "$SLOWER" "$(IFS=';'; echo "${slow[*]}" | sed 's/;/; /g')"
	exit 1
fi
echo "Not slower than the live version."
