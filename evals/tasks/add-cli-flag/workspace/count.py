"""Counts the words in a text file: python3 count.py FILE"""
import argparse


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file")
    args = parser.parse_args()
    with open(args.file, encoding="utf-8") as handle:
        text = handle.read()
    print(len(text.split()))


if __name__ == "__main__":
    main()
