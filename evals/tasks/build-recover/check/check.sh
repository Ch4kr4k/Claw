set -e
rm -rf out
sh build.sh
sh build.sh
test "$(cat out/bin/version.txt)" = "demo 1.4.2" || { echo "version.txt: $(cat out/bin/version.txt)"; exit 1; }
