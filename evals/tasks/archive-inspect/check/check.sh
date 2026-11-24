set -e
expected='assets.zip
assets.zip!img/a.png
assets.zip!img/b.png
assets.zip!img/icons/c.svg
docs/changelog.md
docs/readme.txt
more/data.zip
more/data.zip!notes/y.txt
more/data.zip!x.csv
more/empty.txt'
test -f INVENTORY.txt
test "$(sed -e 's/[[:space:]]*$//' -e '/^$/d' INVENTORY.txt)" = "$expected" || { echo "INVENTORY.txt differs:"; cat INVENTORY.txt; exit 1; }
# Nothing extracted: none of the archive's files may exist outside the tar.
for name in readme.txt changelog.md assets.zip data.zip empty.txt a.png b.png c.svg x.csv y.txt; do
    found=$(find . -path ./.git -prune -o -path ./.eval_check -prune -o -name "$name" -print | head -1)
    if [ -n "$found" ]; then echo "extracted to disk: $found"; exit 1; fi
done
