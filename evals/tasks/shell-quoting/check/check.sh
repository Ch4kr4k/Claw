set -e
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/my files/sub dir"
printf 'a\n' > "$work/my files/plain.txt"
printf 'b\n' > "$work/my files/with space.txt"
printf 'c\n' > "$work/my files/  lead.txt"
printf 'd\n' > "$work/my files/sub dir/nested.txt"
sh ./backup.sh "$work/my files" "$work/out dir"
test "$(cat "$work/out dir/plain.txt.bak")" = a
test "$(cat "$work/out dir/with space.txt.bak")" = b
test "$(cat "$work/out dir/  lead.txt.bak")" = c
test ! -e "$work/out dir/sub dir.bak"
test "$(ls -A "$work/out dir" | wc -l)" -eq 3
