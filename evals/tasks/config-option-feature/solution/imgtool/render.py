"""Turns a config into a render plan."""


def render_plan(config):
    filters = []
    if config["grayscale"]:
        filters.append({"name": "grayscale"})
    if config["blur"] > 0:
        filters.append({"name": "blur", "radius": config["blur"]})
    return {
        "size": [config["width"], config["height"]],
        "title": config["title"],
        "filters": filters,
    }
