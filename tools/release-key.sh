#!/bin/bash
# Makes the key pair that signs Polybius's releases (see crates/server/src/releases.rs): tools/release-key.sh PRIVATE.pem
# writes the private key into PRIVATE.pem (readable by its owner alone) and prints the public key's line, which goes
# into crates/server/src/release-keys (each build then checks releases against it). The private key never goes into
# the repository: it is the release workflow's secret RELEASE_SIGNING_KEY (the file's whole text), and nowhere else
# but a safe place of its keeper's.
set -euo pipefail
if [ $# -ne 1 ] || [ -e "$1" ]; then
	echo "usage: tools/release-key.sh PRIVATE.pem (a file that does not exist yet)" >&2
	exit 2
fi
umask 077
openssl genpkey -algorithm ed25519 -out "$1"
# (The public key's DER form ends with its 32 bytes.)
openssl pkey -in "$1" -pubout -outform DER | tail -c 32 | base64
