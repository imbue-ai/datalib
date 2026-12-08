"""What Picard says about things in the TNG corpus, through the Annotations
app's routes: bookmarks across sources, a label inside a label with a few
things filed under it, stars, a thumbs up and down, comments with a reply,
and an agent's suggestions that wait for him. `curate_tng.py` calls
`annotate` after it files the senior staff.
"""

import os
import sys
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))


def nth(a, q, n=0):
    """The `datalib:node/` name of the `n`th row the search answers for
    `q`, newest first, as the app's search box answers it."""
    found = a.call(
        "unified_grid_and_search_index",
        "GET",
        f"/search?q={urllib.parse.quote(q)}&limit={n + 1}",
    )
    return f"datalib:node/{found['rows'][n]['uuid']}"


def annotate(a):
    thread = nth(a, "is:document source:tng_email")
    reply_thread = nth(a, "is:document source:tng_email", 1)
    slack_thread = nth(a, "is:document source:slack")
    handbook = nth(a, "is:document source:notion")
    issue = nth(a, "is:document source:github")
    missions = a.place("Data", "tng_email", "picard@enterprise.starfleet", "Missions")
    bridge = a.place("Data", "slack", "USS Enterprise NCC-1701-D", "bridge")

    def file(targets, by, shown=None):
        a.annotations(
            "POST", "/file", {"targets": targets, **by, "in": True, "shown_as": shown}
        )

    # Bookmarks, the label the app starts with, found by its name: a thread,
    # a channel and a page, from three sources.
    file([thread, bridge, handbook], {"label": "Bookmarks"})

    # A label inside a label: `label:"Captain's orders (Datalib)"` finds what
    # is filed under both.
    orders = a.annotations("POST", "/labels", {"name": "Captain's orders (Datalib)"})
    first_contact = a.annotations(
        "POST",
        "/labels",
        {"name": "First contact (Datalib)", "parent_uuid": orders["label_uuid"]},
    )
    file([missions], {"label_uuid": orders["label_uuid"]}, "Missions")
    file([thread, reply_thread], {"label_uuid": first_contact["label_uuid"]})
    file([handbook, issue], {"label": "Engineering (Datalib)"})

    # Stars on four things, a thumbs up and a thumbs down.
    for target, stars in [(thread, 5), (handbook, 4), (slack_thread, 3), (issue, 2)]:
        a.annotations("POST", "/rate", {"targets": [target], "stars": stars})
    a.annotations("POST", "/pick", {"targets": [thread], "pick": 1})
    a.annotations("POST", "/pick", {"targets": [slack_thread], "pick": -1})

    # Comments, one with a reply.
    said = a.annotations("POST", "/comments", {"target": thread, "text": "Make it so."})
    a.annotations(
        "POST",
        "/comments",
        {
            "target": f"datalib:annotation/{said['annotation_uuid']}",
            "text": "Aye, Captain.",
        },
    )
    a.annotations(
        "POST",
        "/comments",
        {"target": handbook, "text": "Read before every shift."},
    )

    # An agent's suggestions, of three kinds, that wait for Picard.
    print(
        a.annotations(
            "POST",
            "/proposals",
            {
                "agent": "tng-curator",
                "run": "tng-annotations",
                "annotations": [
                    {
                        "target": missions,
                        "kind": "pick",
                        "value": -1,
                        "reason": "a long list of standing orders",
                        "confidence": 0.4,
                    },
                    {
                        "target": slack_thread,
                        "kind": "filing",
                        "label_uuid": first_contact["label_uuid"],
                        "reason": "the bridge discussed the first contact here",
                        "confidence": 0.7,
                    },
                    {
                        "target": reply_thread,
                        "kind": "rating",
                        "value": 4,
                        "reason": "the reply that settled it",
                        "confidence": 0.5,
                    },
                ],
            },
        )
    )
