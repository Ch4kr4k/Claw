"""python3 -m imgtool.main CONFIG: prints the render plan as JSON."""
import json
import sys

from imgtool.config import ConfigError, load_config
from imgtool.render import render_plan


def main(argv):
    if len(argv) != 2:
        print("usage: python3 -m imgtool.main CONFIG", file=sys.stderr)
        return 2
    try:
        config = load_config(argv[1])
    except ConfigError as error:
        print(f"imgtool: {error}", file=sys.stderr)
        return 1
    print(json.dumps(render_plan(config)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
