#!/usr/bin/env bash
# Builds the doltlite CLI of one release with the WAL checkpoint threshold
# raised, so a writer saves no checkpoint mid-run and a reader's open has
# the whole log to replay.
#   ./build.sh <version> <out_dir>      e.g. ./build.sh 0.51.16 /tmp/dl
set -euo pipefail
v=$1 out=$2
mkdir -p "$out/src-$v"
cd "$out/src-$v"
base=https://github.com/dolthub/doltlite/releases/download/v$v
curl -fsSL -o amalgamation.zip "$base/doltlite-amalgamation-$v.zip"
curl -fsSL -o autoconf.tar.gz "$base/doltlite-autoconf-$v.tar.gz"
unzip -qo amalgamation.zip
tar xzf autoconf.tar.gz
gcc -O2 -w \
  -DCS_WAL_CHECKPOINT_BYTES='(1LL<<40)' -DCS_WAL_CHECKPOINT_CHUNKS=2000000000 \
  -DDOLTLITE_PROLLY=1 -DDOLTLITE_VERSION="\"$v\"" -DSQLITE_CORE -DSQLITE_THREADSAFE=1 \
  -I"doltlite-amalgamation-$v" \
  "doltlite-amalgamation-$v/doltlite.c" \
  "doltlite-autoconf-$v/ext/wasm/bld/doltlite-build/shell.c" \
  -o "$out/doltlite-$v-nockpt" -lpthread -ldl -lm
echo "$out/doltlite-$v-nockpt"
