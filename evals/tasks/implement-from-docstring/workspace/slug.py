def slugify(text, max_length=40):
    """A URL slug for `text`.

    - Lowercase ASCII letters and digits only; accented Latin letters lose
      their accent ("Crème" -> "creme"), other characters are dropped.
    - Runs of whitespace, hyphens and underscores become one hyphen; no
      hyphen at the start or end.
    - At most `max_length` characters, cut at a hyphen when there is one in
      the allowed length (never mid-word unless a single word is too long,
      then that word is cut).
    - An empty result is "untitled".
    """
    raise NotImplementedError
