#!/bin/sh
# Builds the version stamp: out/bin/version.txt
set -e
. ./build.conf
mkdir -p "$OUT_DIR/bin"
python3 tools/stamp.py --name "$PROJECT_NAME" --version-file VERSION > "$OUT_DIR/bin/version.txt"
echo "built $OUT_DIR/bin/version.txt"
