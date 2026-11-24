import re
import unicodedata


def slugify(text, max_length=40):
    """See the task's docstring."""
    ascii_text = unicodedata.normalize("NFKD", text).encode("ascii", "ignore").decode()
    words = re.sub(r"[^a-z0-9\s_-]", "", ascii_text.lower())
    slug = re.sub(r"[\s_-]+", "-", words).strip("-")
    if len(slug) > max_length:
        cut = slug[: max_length + 1]
        slug = cut[: cut.rfind("-")] if "-" in cut[1:] else slug[:max_length]
        slug = slug.strip("-")
    return slug or "untitled"
