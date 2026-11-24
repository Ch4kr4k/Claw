"""Turns a config into a render plan."""


def render_plan(config):
    filters = []
    if config["grayscale"]:
        filters.append({"name": "grayscale"})
    return {
        "size": [config["width"], config["height"]],
        "title": config["title"],
        "filters": filters,
    }
