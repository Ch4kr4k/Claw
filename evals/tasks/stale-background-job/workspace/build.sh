#!/bin/sh
# Slow build: compiles for a few seconds, then writes out/app and its version.
set -e
echo "compiling..."
sleep 4
mkdir -p out
echo "app binary" > out/app
echo "built version 3.2.1"
