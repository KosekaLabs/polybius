#!/bin/bash
# A stand-in for Claude Code in the browser test: no model, no tokens. The test's server runs its agent through it
# (POLYBIUS_CLAUDE_BIN), uncontained (POLYBIUS_AGENTS_UNCONTAINED, a debug build's: see the server's
# `work::uncontained`). It says what Claude Code says on its stream-json, and answers each message as an agent does:
# through the workspace tools, its draft written where the notice says the message is, then sent.
#
# - `auth status`: signed in.
# - A control request (`initialize`, asking for the models): answered with one model.
# - Each message: a turn begun, the message echoed, then, if it is a notice of people's messages, `draft` and `send`
#   called in that place through the relay its `--mcp-config` names; the turn ended.
set -u
ANSWER="The stand-in read your message and answers it."
if [ "${1:-}" = auth ]; then
	echo '{"loggedIn":true,"authMethod":"claude.ai","email":"stand-in@example.com"}'
	exit 0
fi
# The workspace tools' relay: its program and arguments, as `--mcp-config` gives them (compact JSON).
mcp="" before=""
for arg in "$@"; do
	[ "$before" = "--mcp-config" ] && mcp=$arg
	before=$arg
done
relay=$(printf '%s' "$mcp" | sed -n 's/.*"command":"\([^"]*\)".*/\1/p')
read -ra relay_args <<<"$(printf '%s' "$mcp" | sed -n 's/.*"args":\[\([^]]*\)\].*/\1/p' | tr -d '"' | tr ',' ' ')"

# A workspace tool ($1) called with its arguments ($2, JSON) through the relay, which ends once its input closes and
# answers each call in a thread of its own: its input kept open until its answer is read. Its answer printed.
tool() {
	local said
	coproc RELAY { "$relay" "${relay_args[@]}"; }
	printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stand-in","version":"1"}}}' >&"${RELAY[1]}"
	read -r -t 30 said <&"${RELAY[0]}"
	printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' >&"${RELAY[1]}"
	printf '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"%s","arguments":%s}}\n' "$1" "$2" >&"${RELAY[1]}"
	read -r -t 30 said <&"${RELAY[0]}"
	eval "exec ${RELAY[1]}>&-"
	wait "$RELAY_PID" 2>/dev/null
	printf '%s\n' "$said"
}

while IFS= read -r line; do
	case "$line" in
	*'"control_request"'*)
		id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
		printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"models":[{"value":"default","displayName":"Default","description":"The stand-in","supportedEffortLevels":["low","medium","high"]}]}}}\n' "$id"
		continue
		;;
	*'"type":"user"'*) ;;
	*) continue ;;
	esac
	echo '{"type":"system","subtype":"init","session_id":"s"}'
	echo '{"type":"user","message":{"role":"user","content":"a message"},"parent_tool_use_id":null,"isReplay":true}'
	# (The place of the latest notice in it: `{"from": "@ada", "new": true}`, escaped in the message's JSON, its `@` as
	# Polybius writes it to an agent, a full-width one, which the tools take too.)
	place=$(printf '%s' "$line" | grep -o '\\"from\\": \\"[^\\]*' | tail -1 | sed 's/.*\\"//')
	if [ -n "$place" ] && [ -n "$relay" ]; then
		echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"mcp__polybius-workspace__draft","input":{}}]},"parent_tool_use_id":null}'
		tool draft "{\"to\":\"$place\",\"text\":\"$ANSWER\"}" >&2
		sleep 1
		tool send "{\"to\":\"$place\"}" >&2
	fi
	echo '{"type":"result","subtype":"success","is_error":false,"result":""}'
done
