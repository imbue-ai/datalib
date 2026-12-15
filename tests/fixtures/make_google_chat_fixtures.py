#!/usr/bin/env python3
"""Generate the Google Chat fixture: `world.json`, everything Picard's
account can be answered, and the file a message carries.

What it exists to cover:

  * **spaces**: a named space whose messages are threaded, a group chat
    with no name, a direct message, a direct message Data is invited to and
    has not joined, a direct message from an app, and a direct message
    with a deleted account: Tasha Yar's, which lists its messages from
    "Deleted User" and refuses its members and its events, as Google does
  * **messages**: a thread with replies, an edited message, a mention,
    bold text and Google's backslash escapes (`\\!`, `\\*`) in
    `formattedText`, all in the markdown Google writes unless asked for
    Chat's own markup (`markupSyntax`), a link whose label it wrapped,
    a file a person uploaded, a Drive file a message links, reactions
  * **people**: each member's name and address, which tie the source to
    the rest of the corpus by `email:` handle; Guinan, a guest in the
    group chat whose membership gives no address, known by her account's
    id (`google:id/…`), and mentioned there; the ship's computer, an
    app, whose membership gives no name either, so that only its messages
    name it

Every space is read for the first time, so no event is asked for. Field
names are the live API's (2026-12-15); the values are made up. Output is
checked in:

    uv run python tests/fixtures/make_google_chat_fixtures.py
"""

from __future__ import annotations

import json
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

OUT = (
    Path(__file__).resolve().parents[2]
    / "datalib/backend/etl/providers/google_chat/tests/fixtures/google_chat_tng"
)

START = datetime(2369, 4, 2, 8, 0, tzinfo=UTC)

PEOPLE: dict[str, tuple[str, str]] = {
    "users/110000000000000001701": ("Jean-Luc Picard", "picard@enterprise.starfleet"),
    "users/110000000000000001702": ("William Riker", "riker@enterprise.starfleet"),
    "users/110000000000000001703": ("Deanna Troi", "troi@enterprise.starfleet"),
    "users/110000000000000001704": ("Data", "data@enterprise.starfleet"),
    "users/110000000000000001705": ("Geordi La Forge", "laforge@enterprise.starfleet"),
    "users/110000000000000001706": ("Beverly Crusher", "crusher@enterprise.starfleet"),
}
PICARD, RIKER, TROI, DATA, GEORDI, CRUSHER = PEOPLE
# Tasha Yar's account, deleted: Google names it and nothing resolves it.
YAR = "users/110000000000000001707"
# Guinan, a guest from outside the domain: her membership names her and
# gives no address.
GUINAN = "users/110000000000000001708"
GUESTS: dict[str, str] = {GUINAN: "Guinan"}
# The ship's computer, a Chat app.
COMPUTER = "users/110000000000000001709"
APPS: dict[str, str] = {COMPUTER: "Ship's Computer"}

STAFF = "spaces/AAAAStaff01"
GROUP = "spaces/AAAAGroup01"
RIKER_DM = "spaces/AAAARikerDM"
YAR_DM = "spaces/AAAAYarDM01"
# Picard's direct message to Data, who is invited and has not joined.
DATA_DM = "spaces/AAAADataDM01"
COMPUTER_DM = "spaces/AAAACompDM01"

REPORT = "AAAAStaff01/engineering-report"


def stamp(minutes: float) -> str:
    """A time `minutes` after START, with microseconds as Google writes
    them."""
    t = START + timedelta(minutes=minutes, microseconds=123456)
    return t.strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def mention(user: str) -> str:
    """A mention as Google writes it in markdown."""
    return f'<chat-user data-user="{user}"></chat-user>'


def sender(user: str) -> dict[str, Any]:
    if user in APPS:
        return {"name": user, "displayName": APPS[user], "type": "BOT"}
    name = PEOPLE[user][0] if user in PEOPLE else GUESTS.get(user, "Deleted User")
    return {"name": user, "displayName": name, "type": "HUMAN"}


def member(space: str, user: str, state: str = "JOINED") -> dict[str, Any]:
    person: dict[str, Any] = {"name": user, "type": "HUMAN"}
    if user in PEOPLE:
        name, email = PEOPLE[user]
        person |= {"displayName": name, "email": email, "domainId": "enterprise"}
    elif user in APPS:
        person["type"] = "BOT"
    else:
        person["displayName"] = GUESTS[user]
    return {
        "name": f"{space}/members/{user.removeprefix('users/')}",
        "state": state,
        "member": person,
        "createTime": stamp(-60 * 24),
        "role": "ROLE_MEMBER",
    }


def message(
    space: str, n: int, user: str, minutes: float, text: str, thread: int | None = None
) -> dict[str, Any]:
    m: dict[str, Any] = {
        "name": f"{space}/messages/m{n}.m{n}",
        "sender": sender(user),
        "createTime": stamp(minutes),
        "text": text,
        # Google's text with its formatting, ended with a line break.
        "formattedText": text + "\n",
        "markupSyntax": "MARKUP_SYNTAX_MARKDOWN",
        "argumentText": text,
        "thread": {"name": f"{space}/threads/t{thread if thread is not None else n}"},
        "space": {"name": space},
    }
    if thread is not None and thread != n:
        m["threadReply"] = True
    return m


def space(
    name: str, shown: str | None, kind: str, messages: list[dict[str, Any]]
) -> dict[str, Any]:
    s: dict[str, Any] = {
        "name": name,
        "spaceType": kind,
        "type": "ROOM" if kind == "SPACE" else "DM",
        "spaceThreadingState": "THREADED_MESSAGES"
        if kind == "SPACE"
        else "UNTHREADED_MESSAGES",
        "spaceHistoryState": "HISTORY_ON",
        "lastActiveTime": max(m["createTime"] for m in messages),
        "membershipCount": {"joinedDirectHumanUserCount": 0},
    }
    if shown is not None:
        s["displayName"] = shown
    if kind == "DIRECT_MESSAGE":
        s["singleUserBotDm"] = name == COMPUTER_DM
    return s


def staff() -> list[dict[str, Any]]:
    out = [
        message(
            STAFF,
            1,
            PICARD,
            0,
            "Senior staff, the Cardassian border report is due at 1400.",
        ),
        message(STAFF, 2, RIKER, 5, "Away team rotations are posted.", thread=1),
        message(
            STAFF,
            3,
            TROI,
            9,
            "Several of the crew are anxious about the patrol.",
            thread=1,
        ),
        message(
            STAFF,
            4,
            GEORDI,
            30,
            "Engineering report attached. Warp core alignment is nominal.",
        ),
        message(
            STAFF,
            5,
            DATA,
            31,
            "I have reviewed it. The plasma figures are within tolerance.",
        ),
        message(
            STAFF,
            6,
            CRUSHER,
            60,
            "Sickbay needs the cargo bay 2 schematics before the drill.",
        ),
        message(
            STAFF,
            7,
            PICARD,
            61,
            "Data, please prepare the stellar cartography briefing.",
        ),
        message(STAFF, 8, DATA, 62, "Aye, sir. I will have it by 1300 hours."),
        message(STAFF, 9, RIKER, 60 * 24, "Poker game moved to Thursday.", thread=9),
        message(STAFF, 10, DATA, 60 * 24 + 3, "I shall bring the cards.", thread=9),
        message(
            STAFF,
            11,
            GEORDI,
            60 * 24 + 4,
            "Last time you counted every one of them.",
            thread=9,
        ),
    ]
    report = out[3]
    report["attachment"] = [
        {
            "name": f"{report['name']}/attachments/a1",
            "contentName": "engineering_report.txt",
            "contentType": "text/plain",
            "attachmentDataRef": {"resourceName": REPORT},
            "thumbnailUri": "https://chat.google.com/api/get_attachment_url?url_type=THUMBNAIL",
            "downloadUri": "https://chat.google.com/api/get_attachment_url?url_type=DOWNLOAD",
            "source": "UPLOADED_CONTENT",
        }
    ]
    schematics = out[5]
    schematics["attachment"] = [
        {
            "name": f"{schematics['name']}/attachments/a2",
            "contentName": "Cargo bay 2 schematics",
            "contentType": "application/vnd.google-apps.document",
            "driveDataRef": {"driveFileId": "1CargoBayTwoSchematics"},
            "source": "DRIVE_FILE",
        }
    ]
    briefing = out[6]
    briefing["annotations"] = [
        {
            "type": "USER_MENTION",
            "startIndex": 0,
            "length": 4,
            "userMention": {"user": sender(DATA), "type": "MENTION"},
        }
    ]
    briefing["text"] = briefing["argumentText"] = (
        "@Data please prepare the stellar cartography briefing."
    )
    briefing["formattedText"] = (
        f"{mention(DATA)} please prepare the **stellar cartography** briefing.\n"
    )
    aye = out[7]
    aye["text"] = aye["argumentText"] = "Aye, sir. I will have it by 1230 hours."
    aye["formattedText"] = aye["text"] + "\n"
    aye["lastUpdateTime"] = stamp(70)
    out[0]["emojiReactionSummaries"] = [
        {"emoji": {"unicode": "👍"}, "reactionCount": 3},
        {"emoji": {"unicode": "🖖"}, "reactionCount": 1},
    ]
    return out


def world() -> dict[str, Any]:
    staff_messages = staff()
    group_messages = [
        message(
            GROUP, 1, CRUSHER, 60 * 30, "Ten Forward at 1900? Guinan has a new vintage."
        ),
        message(GROUP, 2, TROI, 60 * 30 + 2, "Only if it is chocolate."),
        message(GROUP, 3, PICARD, 60 * 30 + 9, "Count me in."),
        message(GROUP, 4, GUINAN, 60 * 30 + 12, "I will save you a table."),
    ]
    vintage = group_messages[0]
    vintage["annotations"] = [
        {
            "type": "USER_MENTION",
            "startIndex": 21,
            "length": 7,
            "userMention": {"user": sender(GUINAN), "type": "MENTION"},
        }
    ]
    vintage["text"] = vintage["argumentText"] = (
        "Ten Forward at 1900? @Guinan has a new vintage."
    )
    vintage["formattedText"] = (
        f"Ten Forward at 1900? {mention(GUINAN)} has a new vintage.\n"
    )
    riker_messages = [
        message(RIKER_DM, 1, RIKER, 60 * 48, "Captain, a word about the Pegasus?"),
        message(RIKER_DM, 2, PICARD, 60 * 48 + 4, "My ready room, Number One."),
    ]
    yar_messages = [
        message(YAR_DM, 1, YAR, 60 * 72, "Security drill at 0800, Captain."),
        message(
            YAR_DM,
            2,
            PICARD,
            60 * 72 + 1,
            "Make it a surprise, Lieutenant! *Not* a drill.",
        ),
    ]
    # Google escapes in `formattedText` what it shows as typed, CommonMark's way.
    yar_messages[1]["formattedText"] = (
        r"Make it a surprise, Lieutenant\! \*Not\* a drill." + "\n"
    )
    data_messages = [
        message(DATA_DM, 1, PICARD, 60 * 96, "Mr. Data, are you receiving?"),
    ]
    computer_messages = [
        message(
            COMPUTER_DM,
            1,
            COMPUTER,
            60 * 97,
            "William Riker asked to be an editor on Holodeck 3 maintenance schedule",
        ),
    ]
    # Google wraps its markdown at 80 columns, inside a link's label too.
    computer_messages[0]["formattedText"] = (
        "William Riker asked to be an editor on [Holodeck 3 maintenance\n"
        "schedule](https://docs.enterprise.starfleet/d/holodeck-3?role=writer&ts=4a)\n"
    )
    return {
        "spaces": [
            space(STAFF, "Senior Staff", "SPACE", staff_messages),
            space(GROUP, None, "GROUP_CHAT", group_messages),
            space(RIKER_DM, None, "DIRECT_MESSAGE", riker_messages),
            space(YAR_DM, None, "DIRECT_MESSAGE", yar_messages),
            space(DATA_DM, None, "DIRECT_MESSAGE", data_messages),
            space(COMPUTER_DM, None, "DIRECT_MESSAGE", computer_messages),
        ],
        "members": {
            STAFF: [
                member(STAFF, u) for u in (PICARD, RIKER, TROI, DATA, GEORDI, CRUSHER)
            ],
            GROUP: [member(GROUP, u) for u in (PICARD, TROI, CRUSHER, GUINAN)],
            RIKER_DM: [member(RIKER_DM, u) for u in (PICARD, RIKER)],
            DATA_DM: [member(DATA_DM, PICARD), member(DATA_DM, DATA, "INVITED")],
            COMPUTER_DM: [member(COMPUTER_DM, PICARD), member(COMPUTER_DM, COMPUTER)],
        },
        "messages": {
            STAFF: staff_messages,
            GROUP: group_messages,
            RIKER_DM: riker_messages,
            YAR_DM: yar_messages,
            DATA_DM: data_messages,
            COMPUTER_DM: computer_messages,
        },
        "refused": [YAR_DM],
        "files": {REPORT: "files/engineering_report.txt"},
    }


REPORT_TEXT = """\
Engineering report, stardate 46125.3

Warp core: dilithium matrix realigned, efficiency 98.7%.
Plasma conduits: two junctions on deck 36 replaced.
Recommendation: a full diagnostic before the patrol.

Lt. Cmdr. Geordi La Forge
"""


def main() -> None:
    (OUT / "files").mkdir(parents=True, exist_ok=True)
    (OUT / "files/engineering_report.txt").write_text(REPORT_TEXT)
    (OUT / "world.json").write_text(
        json.dumps(world(), indent=1, ensure_ascii=False) + "\n"
    )


if __name__ == "__main__":
    main()
