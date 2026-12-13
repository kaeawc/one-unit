#!/usr/bin/env bash
# Puts one program from a release archive on PATH in CI, after checking the archive's hash.
# Usage: install-tool.sh <program> <sha256> <url of a .tar.gz with the program at its top>
set -euo pipefail

program=$1 sha256=$2 url=$3
archive=$RUNNER_TEMP/$program.tar.gz
curl -fsSL --retry 3 -o "$archive" "$url"
echo "$sha256  $archive" | sha256sum --check --quiet
tar -xzf "$archive" -C "$HOME/.cargo/bin" "$program"
