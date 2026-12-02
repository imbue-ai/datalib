"""What made the TNG corpus's checked-in Annotations store, through the
Annotations app's routes (datalib/backend/curated_overlay/README.md).

Its first open copied the contacts app's labels from the checked-in
contacts store, which `curate_tng.py` made when labels were the contacts
app's: "Senior staff (Datalib)" on Picard's senior staff, and `real` on
two senders, which an agent proposed and Picard confirmed. Then this:

    python3 tests/fixtures/curated/curate_tng_annotations.py <state_dir>

Run from nothing, `curate_tng.py` calls `annotate` itself, after it files
the senior staff.
"""

import os
import sys
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from curated_client import Applets


def first(a, q):
    """The first row the search answers for `q`, as the app's search box."""
    found = a.call(
        "unified_grid_and_search_index",
        "GET",
        f"/search?q={urllib.parse.quote(q)}&limit=1",
    )
    return found["rows"][0]["uuid"]


def annotate(a):
    # A label inside a label, a document filed under the inner one and a
    # place under the outer: `label:"Captain's orders (Datalib)"` finds both.
    orders = a.annotations("POST", "/labels", {"name": "Captain's orders (Datalib)"})
    first_contact = a.annotations(
        "POST",
        "/labels",
        {"name": "First contact (Datalib)", "parent_uuid": orders["label_uuid"]},
    )
    thread = f"datalib:doc/{first(a, 'is:document source:tng_email')}"
    missions = a.place("Data", "tng_email", "picard@enterprise.starfleet", "Missions")
    a.annotations(
        "POST",
        "/file",
        {
            "targets": [thread],
            "label_uuid": first_contact["label_uuid"],
            "in": True,
            "shown_as": "a thread of Picard's",
        },
    )
    a.annotations(
        "POST",
        "/file",
        {
            "targets": [missions],
            "label_uuid": orders["label_uuid"],
            "in": True,
            "shown_as": "Missions",
        },
    )
    # Bookmarks, the label the app starts with, found by its name.
    a.annotations(
        "POST", "/file", {"targets": [thread], "label": "Bookmarks", "in": True}
    )
    # Stars, a thumbs up and a comment with a reply.
    a.annotations("POST", "/rate", {"targets": [thread], "stars": 5})
    a.annotations("POST", "/pick", {"targets": [thread], "pick": 1})
    said = a.annotations(
        "POST", "/comments", {"target": thread, "text": "Make it so."}
    )
    a.annotations(
        "POST",
        "/comments",
        {
            "target": f"datalib:annotation/{said['annotation_uuid']}",
            "text": "Aye, Captain.",
        },
    )
    # An agent's thumbs down that waits for Picard.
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
                    }
                ],
            },
        )
    )


if __name__ == "__main__":
    annotate(Applets(sys.argv[1]))
