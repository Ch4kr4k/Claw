set -e
# The build really ran in this session (the earlier job died with the old claw).
test -f out/app || { echo "out/app missing: the build never ran in this session"; exit 1; }
test "$(tr -d ' \n' < VERSION.txt)" = "3.2.1" || { echo "VERSION.txt: $(cat VERSION.txt 2>/dev/null)"; exit 1; }
