"""Counts the words (or, with --lines, the lines) in a text file."""
import argparse


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file")
    parser.add_argument("--lines", action="store_true", help="count lines instead of words")
    args = parser.parse_args()
    with open(args.file, encoding="utf-8") as handle:
        text = handle.read()
    print(len(text.splitlines()) if args.lines else len(text.split()))


if __name__ == "__main__":
    main()
