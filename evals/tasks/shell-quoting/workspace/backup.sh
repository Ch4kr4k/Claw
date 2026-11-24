#!/bin/sh
# Copies every regular file of SOURCE_DIR into DEST_DIR, adding ".bak".
# usage: backup.sh SOURCE_DIR DEST_DIR
src=$1
dest=$2
mkdir -p $dest
for file in $(ls $src); do
    if [ -f $src/$file ]; then
        cp $src/$file $dest/$file.bak
    fi
done
