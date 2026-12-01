#!/bin/bash
# Makes a release's archive of Polybius, as the release workflow does (.github/workflows/release.yaml), and signs it
# when given the key: the archive and signature an installation that updates from its releases downloads (see
# crates/server/src/releases.rs for their layout and what the signature signs).
#
#   tools/release-archive.sh TAG [--target TRIPLE] [--server BINARY] [--web DIR] [--key PRIVATE.pem] [--out DIR]
#
# TAG is the release's, vN-phase.i. TRIPLE: x86_64-unknown-linux-musl or aarch64-unknown-linux-musl (this machine's
# by default). Without --server, the server is built for TRIPLE (`$CARGO build --release`, CARGO=cargo unless given:
# the workflow gives `cargo zigbuild`), stamped with TAG and the commit checked out; without --web, the web client is
# built by Trunk. --key: the private key (tools/release-key.sh) the archive is signed with, with OpenSSL; without it,
# the archive is not signed. --out: where they go (dist-release by default). It prints the files it made.
set -euo pipefail
usage() { sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
[ $# -ge 1 ] || usage
TAG=$1; shift
[[ $TAG =~ ^v[1-9][0-9]*-[a-z]+\.(0|[1-9][0-9]*)$ ]] || { echo "$TAG is not a release's tag (vN-phase.i)" >&2; exit 2; }
case "$(uname -m)" in
	x86_64) TARGET=x86_64-unknown-linux-musl ;;
	aarch64 | arm64) TARGET=aarch64-unknown-linux-musl ;;
	*) TARGET= ;;
esac
SERVER= WEB= KEY= OUT=dist-release
while [ $# -gt 0 ]; do
	[ $# -ge 2 ] || usage
	case "$1" in
		--target) TARGET=$2 ;;
		--server) SERVER=$2 ;;
		--web) WEB=$2 ;;
		--key) KEY=$2 ;;
		--out) OUT=$2 ;;
		*) usage ;;
	esac
	shift 2
done
# (The paths given are the caller's: made whole before going to the repository's top.)
whole() { [ -z "$1" ] || realpath -m -- "$1"; }
SERVER=$(whole "$SERVER") WEB=$(whole "$WEB") KEY=$(whole "$KEY") OUT=$(whole "$OUT")
cd "$(dirname "$0")/.."
case "$TARGET" in
	x86_64-unknown-linux-musl | aarch64-unknown-linux-musl) ;;
	*) echo "Polybius's releases are built for x86_64-unknown-linux-musl and aarch64-unknown-linux-musl, not '$TARGET'" >&2; exit 2 ;;
esac
NAME="polybius-$TAG-$TARGET"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"

if [ -z "$SERVER" ]; then
	COMMIT=$(git rev-parse HEAD)
	# (What `polybius version` and the Updates section say it is.)
	POLYBIUS_COMMIT=$COMMIT POLYBIUS_REF=$TAG POLYBIUS_BUILT_AT="$(date +%s)000" \
		${CARGO:-cargo} build --release --locked -p polybius-server --target "$TARGET"
	SERVER="${CARGO_TARGET_DIR:-$PWD/target}/$TARGET/release/polybius"
fi
if [ -z "$WEB" ]; then
	(cd crates/web && trunk build --release --dist "$WORK/web-built")
	WEB="$WORK/web-built"
fi
[ -f "$SERVER" ] || { echo "there is no server at $SERVER" >&2; exit 1; }
[ -f "$WEB/index.html" ] || { echo "there is no web client in $WEB (no index.html)" >&2; exit 1; }

ROOT="$WORK/$NAME"
mkdir -p "$ROOT/tests/e2e"
install -m 0755 "$SERVER" "$ROOT/polybius"
cp -R "$WEB" "$ROOT/web"
cp crates/web/tests/e2e/app.test.mjs crates/web/tests/e2e/engines.mjs "$ROOT/tests/e2e/"
cp LICENSE NOTICE README.md "$ROOT/"
# (The same archive from the same files: names sorted, no owners, the same modes, every date the commit's.)
STAMP=$(git log -1 --format=%ct 2>/dev/null || date +%s)
tar --sort=name --owner=0 --group=0 --numeric-owner --mode=u+rwX,go+rX,go-w --mtime="@$STAMP" -C "$WORK" -cf - "$NAME" | gzip -n -9 >"$OUT/$NAME.tar.gz"
echo "$OUT/$NAME.tar.gz"

if [ -n "$KEY" ]; then
	SHA=$(sha256sum "$OUT/$NAME.tar.gz" | cut -d' ' -f1)
	printf 'polybius release\ntag %s\narchive %s\nsha256 %s\n' "$TAG" "$NAME.tar.gz" "$SHA" >"$WORK/statement"
	openssl pkeyutl -sign -inkey "$KEY" -rawin -in "$WORK/statement" | base64 -w0 >"$OUT/$NAME.tar.gz.sig"
	echo >>"$OUT/$NAME.tar.gz.sig"
	echo "$OUT/$NAME.tar.gz.sig"
fi
