"""What makes the TNG corpus's `datalib_curated/`: Picard's contacts,
annotations, mutes and *Home*, made through the applets' routes on the
TNG root, as a person and an agent would make them. `make_curated.py`
runs it for every build (`//tests/fixtures/curated:tng`), so the demo's
curated stores are always this build's, made by this build's routes
(datalib/backend/curated_overlay/README.md).

    python3 tests/fixtures/curated/curate_tng.py <state_dir>

curates a root `serve_applets.sh` serves, by hand.
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from curate_tng_annotations import annotate
from curated_client import Applets, png


def curate(a):

    picard = a.make(
        "Jean-Luc Picard",
        [
            "email:picard@enterprise.starfleet",
            "email:jlpicard@enterprise.starfleet",
            "email:jlpicard@starfleet.gov",
            "email:jean-luc.picard@enterprise.starfleet.invalid",
            "tel:+12025550101",
            "slack:T_NCC1701D/U_PICARD",
            "slack:T1701D/U0PICARD",
            "discord:170100000000000001",
            "linkedin:jlpicard",
            "github:jlpicard",
            "gitlab:gitlab.com/jlpicard",
        ],
    )
    a.contacts(
        "POST",
        "/stopped_working",
        {"handle": "email:jlpicard@starfleet.gov", "contact_id": picard, "by": "2364"},
    )
    a.contacts("POST", "/me", {"contact_id": picard, "me": True})

    riker = a.make(
        "William T. Riker",
        [
            "email:riker@enterprise.starfleet",
            "email:riker@enterprise.org",
            "email:wriker@enterprise.starfleet",
            "email:will.riker@alaska.earth",
            "tel:+17015550101",
            "slack:T_NCC1701D/U_RIKER",
            "discord:170100000000000002",
            "linkedin:wriker",
            "github:wtriker",
            "gitlab:gitlab.com/wtriker",
        ],
    )
    # Signal knows him as "Will Riker": a contact of its own, then merged.
    will = a.make("Will Riker", ["signal_aci:0195683a-d140-87f9-bdf6-234da6d6880c"])
    a.contacts("POST", "/merge", {"from": will, "into": riker})
    a.contacts("PUT", f"/photo/{riker}", raw=png(), ctype="image/png")
    a.edit_fields(
        riker,
        [
            {
                "field_id": "f-riker-title",
                "kind": "title",
                "label": None,
                "value": "First Officer",
                "copied_from": {"source_id": "tng_contacts", "key": "Bridge#tng-riker"},
            },
            {
                "field_id": "f-riker-plays",
                "kind": "other",
                "label": "plays",
                "value": "Trombone",
                "copied_from": None,
            },
        ],
        note="Made up, for the TNG fixture's curated overlay.",
    )

    data = a.make(
        "Data",
        [
            "email:data@enterprise.starfleet",
            "tel:+17015550102",
            "slack:T_NCC1701D/U_DATA",
            "discord:170100000000000003",
            "linkedin:datasoong",
            "github:data-soong",
            "signal_aci:0195683a-d140-87f9-bdf6-234da6d68811",
        ],
    )
    troi = a.make(
        "Deanna Troi",
        [
            "email:troi@enterprise.starfleet",
            "tel:+17015550105",
            "tel:+12025550103",
            "discord:170100000000000004",
            "signal_aci:0195683a-d140-87f9-bdf6-234da6d68814",
        ],
    )
    worf = a.make(
        "Worf",
        [
            "email:worf@enterprise.starfleet",
            "tel:+12025550102",
            "tel:+17015550104",
            "slack:T_NCC1701D/U_WORF",
            "slack:T1701D/U0WORF",
            "discord:170100000000000005",
            "signal_aci:0195683a-d140-87f9-bdf6-234da6d68813",
        ],
    )
    geordi = a.make(
        "Geordi La Forge",
        [
            "email:glaforge@enterprise.starfleet",
            "email:laforge@enterprise.starfleet",
            "email:geordi.laforge@enterprise.starfleet.invalid",
            "tel:+12025550104",
            "tel:+17015550103",
            "discord:170100000000000006",
            "signal_aci:0195683a-d140-87f9-bdf6-234da6d68812",
        ],
    )
    beverly = a.make(
        "Beverly Crusher",
        [
            "email:beverly.crusher@enterprise.starfleet.invalid",
            "tel:+17015550106",
            "discord:170100000000000007",
            "tel:+12025550142",
        ],
    )
    # Wesley's number, linked to his mother by mistake and taken off.
    a.contacts("POST", "/unlink", {"handle": "tel:+12025550142", "contact_id": beverly})
    # Robert and Marie Picard share the vineyard's address: each has it.
    a.make("Robert Picard", ["email:vineyard@labarre.earth"])
    marie = a.make("Marie Picard", ["email:marie@labarre.earth"])
    a.contacts(
        "POST",
        "/link",
        {
            "handle": "email:vineyard@labarre.earth",
            "contact_id": marie,
            "held": "share",
        },
    )
    # A group contact: the ship's status mail.
    a.make("Enterprise systems", ["email:lcars@enterprise.starfleet"], kind="group")

    # An agent proposes; Picard confirms some, turns one down, leaves one.
    print(
        a.contacts(
            "POST",
            "/proposals",
            {
                "agent": "tng-curator",
                "run": "tng-seed",
                "contacts": [
                    {
                        "contact_id": worf,
                        "handles": ["gitlab:gitlab.com/worf-rozhenko"],
                        "reason": "GitLab's name for the account is Worf",
                        "confidence": 0.8,
                    },
                    {
                        "contact_id": data,
                        "handles": ["tel:+15551234001"],
                        "reason": "Beeper shows this number as Mr. Data",
                        "confidence": 0.6,
                    },
                    {
                        "contact_id": worf,
                        "handles": ["tel:+12025550153"],
                        "reason": "a security chief's number",
                        "confidence": 0.3,
                    },
                ],
            },
        )
    )
    a.contacts(
        "POST",
        "/review/confirm",
        {"subjects": ["gitlab:gitlab.com/worf-rozhenko"]},
    )
    a.contacts("POST", "/review/reject", {"subjects": ["tel:+12025550153"]})

    # The agent's `real` on two senders, which Picard confirmed:
    a.annotations(
        "POST",
        "/proposals",
        {
            "agent": "tng-curator",
            "run": "tng-seed",
            "annotations": [
                {
                    "target": "email:lcars@enterprise.starfleet",
                    "kind": "filing",
                    "role": "real",
                    "value": 1,
                    "reason": "the ship's own status mail",
                    "confidence": 0.9,
                },
                {
                    "target": "email:prizes@quarks.example",
                    "kind": "filing",
                    "role": "real",
                    "value": 0,
                    "reason": "a prize draw nobody entered",
                    "confidence": 0.9,
                },
            ],
        },
    )
    waiting = a.annotations("GET", "/suggestions")["suggestions"]
    a.annotations(
        "POST",
        "/review/confirm",
        {"annotations": [w["annotation_uuid"] for w in waiting]},
    )
    senior = [
        f"datalib:contact/{c}"
        for c in (picard, riker, data, troi, worf, geordi, beverly)
    ]
    a.annotations(
        "POST",
        "/file",
        {"targets": senior, "label": "Senior staff (Datalib)", "in": True},
    )
    a.annotations(
        "POST",
        "/file",
        {
            "targets": ["tel:+12025550142"],
            "label": "Senior staff (Datalib)",
            "in": False,
        },
    )
    annotate(a)

    # Minor problems, muted: two by Picard, one by an agent, and an info row.
    print(
        a.mute(
            [
                "6df47df9-b6ad-5372-942e-5db5e4d068bb",  # claude-api: a stardate is no date
                "1860e56d-3cbf-504d-ab0b-df061b1bfe4a",  # slack: a call block, not shown
            ]
        )
    )
    print(
        a.mute(["4a7fcf9d-734b-5848-8e07-f0cd6bcd7491"], agent="tng-curator")
    )  # whatsapp: a missing photo

    # Home: a folder of links to places across sources, a folder in it with
    # nothing in it yet, and a link straight under Home.
    away = a.folder("Away missions")
    a.folder("Senior staff folder", parent=away)
    for path, name in [
        (("Data", "tng_email", "picard@enterprise.starfleet", "Missions"), "Missions"),
        (("Data", "slack", "USS Enterprise NCC-1701-D", "bridge"), "bridge"),
        (
            ("Data", "notion", "Bridge Operations Handbook"),
            "Bridge Operations Handbook",
        ),
    ]:
        a.link(a.place(*path), name, parent=away)
    a.link(a.place("Manage", "Sources", "tng_email"), "tng_email", parent=away)
    ten_forward = a.place("Data", "slack", "USS Enterprise NCC-1701-D", "ten-forward")
    a.link(ten_forward, "ten-forward")
    # An applet and a label under Home: links the tree resolves outside the
    # index, the applet from the config and the label from the Annotations
    # store.
    a.link("datalib:applet/datalib_contacts", "Contacts")
    senior_label = a.place("Applets", "Annotations", "Senior staff (Datalib)")
    a.link(senior_label, "Senior staff (Datalib)")


if __name__ == "__main__":
    curate(Applets(sys.argv[1]))
