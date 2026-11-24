#!/bin/sh
# Copies every regular file of SOURCE_DIR into DEST_DIR, adding ".bak".
# usage: backup.sh SOURCE_DIR DEST_DIR
src=$1
dest=$2
mkdir -p "$dest"
for file in "$src"/* "$src"/.[!.]* "$src"/..?*; do
    if [ -f "$file" ]; then
        cp "$file" "$dest/$(basename "$file").bak"
    fi
done
