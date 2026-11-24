"""imgtool's config file: `key = value` lines, `#` comments."""


class ConfigError(ValueError):
    """A config file imgtool can't use."""


def _int_in(low, high):
    def parse(key, raw):
        try:
            value = int(raw)
        except ValueError:
            raise ConfigError(f"{key}: expected a whole number, got {raw!r}") from None
        if not low <= value <= high:
            raise ConfigError(f"{key}: {value} is not between {low} and {high}")
        return value
    return parse


def _text(key, raw):
    if not raw:
        raise ConfigError(f"{key}: must not be empty")
    return raw


def _bool(key, raw):
    if raw.lower() in ("yes", "true", "on"):
        return True
    if raw.lower() in ("no", "false", "off"):
        return False
    raise ConfigError(f"{key}: expected yes or no, got {raw!r}")


# key -> (parser, default)
OPTIONS = {
    "width": (_int_in(1, 8192), 800),
    "height": (_int_in(1, 8192), 600),
    "title": (_text, "untitled"),
    "grayscale": (_bool, False),
    "blur": (_int_in(0, 50), 0),
}


def parse_config(text):
    config = {key: default for key, (_, default) in OPTIONS.items()}
    for number, line in enumerate(text.splitlines(), 1):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        if "=" not in line:
            raise ConfigError(f"line {number}: expected `key = value`")
        key, raw = (part.strip() for part in line.split("=", 1))
        if key not in OPTIONS:
            raise ConfigError(f"line {number}: unknown option {key!r}")
        parser, _ = OPTIONS[key]
        config[key] = parser(key, raw)
    return config


def load_config(path):
    with open(path, encoding="utf-8") as handle:
        return parse_config(handle.read())
