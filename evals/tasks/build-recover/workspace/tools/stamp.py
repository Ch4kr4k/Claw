"""Prints `<name> <version>`."""
import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--name", required=True)
parser.add_argument("--version-file", required=True)
args = parser.parse_args()
if not args.name:
    sys.exit("stamp.py: --name must not be empty")
with open(args.version_file, encoding="utf-8") as handle:
    print(f"{args.name} {handle.read().strip()}")
