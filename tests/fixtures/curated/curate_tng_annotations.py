"""What Picard says about things in the TNG corpus, through the Annotations
app's routes: bookmarks across sources, a label inside a label with a few
things filed under it, stars, a thumbs up and down, comments with a reply,
an agent's suggestions that wait for him, and the problems he muted.
`curate_tng.py` calls `annotate` and `mute` after it files the senior staff.
"""

import os
import sys
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))


def document(a, source, subject):
    """The `datalib:node/` name of the one document of `source` named
    `subject`, found as the app's search box finds it. By name, so a
    document added to the corpus does not move an annotation. `subject:`
    also keeps the documents under it, such as a page's comment threads."""
    q = f'is:document source:{source} subject:"{subject}"'
    rows = a.call(
        "unified_grid_and_search_index",
        "GET",
        f"/search?q={urllib.parse.quote(q)}&limit=100",
    )["rows"]
    found = [r for r in rows if r.get("name") == subject]
    if len(found) != 1:
        raise SystemExit(f"{q}: wanted one document, found {len(found)}")
    return f"datalib:node/{found[0]['uuid']}"


def mute(a):
    """Minor problems, muted: two by Picard, and one an agent suggested and
    he said Yes to."""
    a.annotations(
        "POST",
        "/file",
        {
            "targets": [
                "datalib:node/00000000-0000-8ca5-8d66-23a72e8fac26",
                "datalib:node/00000000-0000-84fa-98a1-d2ea00248fb5",
            ],
            "shown_as": [
                "claude-api: a stardate is no date",
                "facebook: a photo's key",
            ],
            "role": "muted",
            "in": True,
        },
    )
    missing_photo = "datalib:node/00000000-0000-8e48-a139-88f6c66d8395"
    a.annotations(
        "POST",
        "/proposals",
        {
            "agent": "tng-curator",
            "annotations": [
                {
                    "target": missing_photo,
                    "shown_as": "whatsapp: a missing photo",
                    "kind": "filing",
                    "role": "muted",
                    "reason": "the backup never held it",
                }
            ],
        },
    )
    said = a.annotations("POST", "/about", {"targets": [missing_photo]})
    a.annotations(
        "POST",
        "/review/confirm",
        {"annotations": [s["annotation_uuid"] for s in said["about"][missing_photo]]},
    )


def annotate(a):
    thread = document(a, "tng_email", "Mission Briefing — Sector 001")
    reply_thread = document(a, "tng_email", "Captain's Log — Stardate 80124.1")
    slack_thread = document(a, "slack", "Mr. Data, status report.")
    handbook = document(a, "notion", "Bridge Operations Handbook")
    pull = document(
        a,
        "github",
        "Add holodeck safety interlock for live phaser fire (replicator-firmware#43)",
    )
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
    file([handbook, pull], {"label": "Engineering (Datalib)"})

    # Stars on four things, a thumbs up and a thumbs down.
    for target, stars in [(thread, 5), (handbook, 4), (slack_thread, 3), (pull, 2)]:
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
