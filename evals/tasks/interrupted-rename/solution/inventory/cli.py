import sys

from inventory import parser


def main(argv):
    for row in argv:
        item = parser.parse_record(row)
        print(f"{item['sku']}: {item['qty']}")


if __name__ == "__main__":
    main(sys.argv[1:])
