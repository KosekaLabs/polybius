#!/bin/bash
# Polybius's whole check before an update, on the server it runs on: every check, in order, and a record of how it went
# for the commit it ran on. tools/ci.sh [record-file]: run from anywhere; exit 0 only if every step passed.
# Gentle on a shared server: the lowest priority, two build jobs at most. Each step's output is kept in
# $CI_LOGS/<commit> (~/tmp/ci/<commit> if not given).
set -u
cd "$(dirname "$0")/.." || exit 2
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
COMMIT=$(git rev-parse HEAD)
DIRTY=$(git status --porcelain --untracked-files=no | head -1)
LOGS="${CI_LOGS:-$HOME/tmp/ci}/$(git rev-parse --short HEAD)"
rm -rf "$LOGS" && mkdir -p "$LOGS"
# (Every step at the lowest priority.)
renice -n 19 -p $$ >/dev/null
# (The server's tests open many databases at once: as many open files as the system lets.)
ulimit -n "$(ulimit -Hn)" 2>/dev/null || true
FAILED=()
STARTED=$(date -u +%FT%TZ)

step() { # step NAME COMMAND...: runs it, keeps its output, says how it went
	local name=$1; shift
	local log="$LOGS/${name// /-}.log"
	local t0=$SECONDS
	if ("$@") >"$log" 2>&1; then
		echo "ok    $name ($((SECONDS - t0)) s)"
	else
		echo "FAIL  $name ($((SECONDS - t0)) s): $log"
		tail -25 "$log" | sed 's/^/      /'
		FAILED+=("$name")
	fi
}

echo "== Polybius CI on $COMMIT${DIRTY:+ (uncommitted changes: this round does not count)}"
# This tree's own crates are built anew, from this tree: cargo keys a workspace's crates by their path within it, so
# another checkout sharing the build folder (CARGO_TARGET_DIR) leaves builds of its own code there that cargo takes as
# this one's. Their dependencies stay built.
step "own crates built anew" bash -c 'cargo clean -p polybius-server -p polybius-protocol -p polybius-web &&
	cargo clean -p polybius-protocol -p polybius-web --target wasm32-unknown-unknown'
# (Clippy passes only with no lint at all: `-D warnings`; cargo's own notes about the workspace do not count.)
step "server clippy" cargo clippy -p polybius-server -p polybius-protocol --all-targets -- -D warnings
step "server tests" cargo test -p polybius-server -p polybius-protocol
step "web clippy" bash -c 'cd crates/web && cargo clippy --target wasm32-unknown-unknown -- -D warnings'
step "web tests" bash -c 'cd crates/web && cargo test'
for t in crates/web/tests/prompt/*.test.mjs crates/web/tests/voice/*.test.mjs crates/web/tests/ui/*.test.mjs; do
	step "js $(basename "$t" .test.mjs)" node "$t"
done
step "server build" cargo build -p polybius-server
step "web build" bash -c 'cd crates/web && trunk build'
# (The server just built, wherever cargo put it: the browser test and the speed check run that one.)
export POLYBIUS_SERVER="${POLYBIUS_SERVER:-${CARGO_TARGET_DIR:-$PWD/target}/debug/polybius}"
# The machine's own settings for the browser steps are in the file $POLYBIUS_CI_ENV (~/tmp/ci/env if not given),
# outside the repository, read when there: where Playwright is (POLYBIUS_PLAYWRIGHT, PLAYWRIGHT_BROWSERS_PATH; without
# them, the Gecko and WebKit steps fail), how the browsers draw, and a marker to wait for.
CI_ENV="${POLYBIUS_CI_ENV:-$HOME/tmp/ci/env}"
# shellcheck disable=SC1090
[ -f "$CI_ENV" ] && . "$CI_ENV"
# (While the file POLYBIUS_ALONE_MARKER names exists, another program on this machine is timing itself alone: no
# browser starts, the steps wait for it to go, so neither disturbs the other's timings. Not given: nothing to wait for.
# Never for ever: a marker still there after ALONE_WAIT seconds, 7200 if not given, was left behind; said, and gone
# on.)
alone_wait() {
	[ -n "${POLYBIUS_ALONE_MARKER:-}" ] || return 0
	local since=$SECONDS
	while [ -e "$POLYBIUS_ALONE_MARKER" ]; do
		if [ $((SECONDS - since)) -ge "${ALONE_WAIT:-7200}" ]; then
			echo "      $POLYBIUS_ALONE_MARKER still there after ${ALONE_WAIT:-7200} s, left behind: going on"
			return 0
		fi
		sleep 20
	done
}
# The browser test: every flow on a computer and on a phone's screen, the blur check and the speed limits. Each run
# through tools/e2e-run.sh, with a time limit of its own (RUN_TIMEOUT seconds, 1800 if not given, its waits for a quiet
# machine left out): one past it ends, saying so and in which step, with all it started, so a page or an engine stuck
# never holds the round for ever.
RUN_TIMEOUT="${RUN_TIMEOUT:-1800}"
# (The speed comparisons' runs, each engine's, kept with this round's logs.)
export SPEED_LOGS="$LOGS/speed-runs"
alone_wait
step "browser test" tools/e2e-run.sh "$RUN_TIMEOUT"
grep -hE "measured:" "$LOGS"/browser-test.log 2>/dev/null | sed 's/^/      /'
# The same, the person's page in Gecko and in WebKit (tests/e2e/engines.mjs, through Playwright): Polybius works in all
# three engines.
for engine in firefox webkit; do
	alone_wait
	step "browser test in $engine" env POLYBIUS_E2E_ENGINE=$engine tools/e2e-run.sh "$RUN_TIMEOUT"
	grep -hE "measured" "$LOGS/browser-test-in-$engine.log" 2>/dev/null | sed 's/^/      /'
done
# An agent's answer, in each engine: the browser test's own run with an agent (POLYBIUS_E2E_AGENT: the server's agent
# uncontained, its harness a stand-in; see crates/web/tests/e2e/claude-stand-in.sh), its steps alone.
for engine in chromium firefox webkit; do
	alone_wait
	step "agent's answer in $engine" env POLYBIUS_E2E_ENGINE=$engine POLYBIUS_E2E_AGENT=1 \
		POLYBIUS_E2E_ONLY="^(the first account|an agent answers)" tools/e2e-run.sh "$RUN_TIMEOUT"
done
# Speed against the live version, in each engine: no more than 20 % slower (tools/speed-vs-live.sh).
for engine in chromium firefox webkit; do
	alone_wait
	step "speed vs live in $engine" env POLYBIUS_E2E_ENGINE=$engine tools/speed-vs-live.sh
	grep -hE "measured:|^live:" "$LOGS/speed-vs-live-in-$engine.log" 2>/dev/null | sed 's/^/      /'
done

RESULT=$([ ${#FAILED[@]} -eq 0 ] && echo passed || echo failed)
[ -n "$DIRTY" ] && RESULT="$RESULT, uncommitted changes"
echo "== $RESULT${FAILED:+: ${FAILED[*]}} (logs in $LOGS)"
if [ -n "${1:-}" ]; then
	printf '{"commit":"%s","started":"%s","ended":"%s","result":"%s","failed":"%s","logs":"%s"}\n' \
		"$COMMIT" "$STARTED" "$(date -u +%FT%TZ)" "$RESULT" "${FAILED[*]:-}" "$LOGS" >>"$1"
fi
[ "$RESULT" = passed ]
