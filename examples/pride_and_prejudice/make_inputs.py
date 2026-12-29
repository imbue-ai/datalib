"""Turn the story into the files each of Elizabeth's sources reads, the
shapes a real export or app leaves: her letters as a Google Takeout
`.mbox`, her address book as vCards with each face, her calendar as an
`.ics`, her texts with Jane as a Messages `chat.db`, her photographs as a
Photos library, her family's WhatsApp as the spec `whatsapp-make-fixture`
encrypts, her walks as the spec `datalib-step synthesize garmin`
answers, her GPS tracks as `.gpx` files (`tracks.py`), her places on
Google Maps as a Google Takeout folder, and a Markdown note on how every picture in them was made. `build_library.py` runs `write_all`; the source each lands in
is named in README.md.

    make_inputs.py <out_dir>
"""

from __future__ import annotations

import base64
import csv
import email.utils
import hashlib
import json
import re
import sys
import textwrap
import tomllib
import uuid
from datetime import UTC, datetime, timedelta
from email.message import EmailMessage
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
sys.path.insert(0, str(Path(__file__).parents[2] / "tests" / "fixtures"))
# The fixture generators this library shares with the TNG corpus.
import drive
import make_apple_messages_db
import make_apple_photos_library
from pictures import MODEL, plan, portrait_id, read_drawn, read_made
from scenes import write_novel
from story import Beat, Image, Person, Place, Story, load
from tracks import write_tracks

UNIX = datetime(1970, 1, 1, tzinfo=UTC)
APPLE = datetime(2001, 1, 1, tzinfo=UTC)

# Every id this library mints says it is made up: a uuid from this
# namespace and the thing's own name.
NAMESPACE = uuid.UUID("1813a000-0128-4d00-8000-000000001813")


def made_uuid(*parts: str) -> str:
    return str(uuid.uuid5(NAMESPACE, "/".join(parts))).upper()


def ms(at: datetime) -> int:
    return int((at - UNIX) / timedelta(milliseconds=1))


def jid(p: Person) -> str:
    assert p.tel, p.id
    return p.tel.lstrip("+") + "@s.whatsapp.net"


def address(p: Person, at: datetime) -> str:
    return email.utils.formataddr((p.name, p.email_on(at)))


# ── Letters: a Google Takeout mbox ──────────────────────────────────


def gmail_id(text: str) -> str:
    return str(int(hashlib.blake2b(text.encode(), digest_size=7).hexdigest(), 16))


def write_mbox(story: Story, out: Path) -> None:
    me = story.people[story.me]
    # Each thread's letters so far: its Message-ID, the chain it answers,
    # and everyone it went between.
    threads: dict[str, list[tuple[str, list[str], set[str]]]] = {}
    parts = []
    for b in story.of_kind("email"):
        sender = story.people[b.need("from")]
        msg = EmailMessage()
        thread = b.get("thread", re.sub(r"^((Re|Fw): )+", "", b.need("subject")))
        thread_id = gmail_id(thread)
        slug = b.get("id") or re.sub(
            r"[^a-z0-9]+", "-", b.need("subject").lower()
        ).strip("-")
        domain = sender.email_on(b.at).split("@")[1]
        mid = f"<{b.at:%Y%m%d%H%M}.{slug}@{domain}>"
        sent = sender.id == me.id
        labels = ["Sent"] if sent else ["Inbox"]
        labels += b.get("labels", [])
        msg["X-GM-THRID"] = thread_id
        msg["X-Gmail-Labels"] = ",".join(labels)
        msg["Delivered-To"] = me.first_email
        msg["Message-Id"] = mid
        # A letter answers the last one in its thread that its writer sent
        # or received; Gmail's thread id groups the rest.
        earlier = threads.setdefault(thread_id, [])
        answers = [e for e in earlier if sender.id in e[2]]
        chain: list[str] = []
        if answers:
            parent, above, _ = answers[-1]
            chain = [*above, parent]
            msg["In-Reply-To"] = parent
            msg["References"] = " ".join(chain)
        earlier.append((mid, chain, {sender.id, *b.need("to"), *b.get("cc", [])}))
        msg["From"] = address(sender, b.at)
        msg["To"] = ", ".join(address(story.people[p], b.at) for p in b.need("to"))
        if b.get("cc"):
            msg["Cc"] = ", ".join(address(story.people[p], b.at) for p in b.get("cc"))
        msg["Subject"] = b.need("subject")
        msg["Date"] = email.utils.format_datetime(b.at)
        msg.set_content(textwrap.dedent(b.need("body")).strip() + "\n")
        if b.get("image"):
            img = story.image(b.get("image"), b.where)
            msg.add_attachment(
                img.file.read_bytes(),
                maintype="image",
                subtype="jpeg",
                filename=b.get("image_name", f"{img.id}.jpg"),
            )
        envelope = b.at.strftime("%a %b %d %H:%M:%S +0000 %Y")
        text = msg.as_string()
        # mboxrd: a body line that starts "From " is quoted.
        body = "\n".join(
            (">" + line if line.startswith("From ") else line)
            for line in text.splitlines()
        )
        # Takeout's envelope names the message's own Gmail id, which the
        # ingest keys each message by.
        parts.append(f"From {gmail_id(mid)}@xxx {envelope}\n{body}\n")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\n".join(parts))


# ── The address book: vCards with each face ─────────────────────────


def vcard_text(p: Person, photo: bytes | None) -> str:
    def fold(line: str) -> str:
        return "\r\n ".join(line[i : i + 74] for i in range(0, len(line), 74))

    lines = [
        "BEGIN:VCARD",
        "VERSION:3.0",
        f"UID:pp-{p.id}",
        f"N:{p.family};{p.given};;;",
        f"FN:{p.name}",
    ]
    if p.nickname:
        lines.append(f"NICKNAME:{p.nickname}")
    for i, e in enumerate(p.emails):
        lines.append(f"EMAIL;TYPE=HOME{',PREF' if i == 0 else ''}:{e}")
    if p.tel:
        lines.append(f"TEL;TYPE=CELL:{p.tel}")
    if p.org:
        lines.append(f"ORG:{p.org}")
    if p.title:
        lines.append(f"TITLE:{p.title}")
    if p.note:
        lines.append("NOTE:" + p.note.replace("\n", "\\n").replace(",", "\\,"))
    if photo:
        lines.append(
            fold("PHOTO;ENCODING=B;TYPE=JPEG:" + base64.b64encode(photo).decode())
        )
    lines.append("END:VCARD")
    return "\r\n".join(lines) + "\r\n"


def write_vcards(story: Story, out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    cards = []
    for p in story.people.values():
        if not p.in_address_book:
            continue
        avatar = story.images.get(f"avatar_{p.id}")
        photo = avatar.file.read_bytes() if avatar and avatar.file.exists() else None
        cards.append(vcard_text(p, photo))
    (out / "Elizabeth.vcf").write_text("".join(cards))


# ── The calendar ────────────────────────────────────────────────────


def ics_escape(s: str) -> str:
    return (
        textwrap.dedent(s)
        .strip()
        .replace("\\", "\\\\")
        .replace(";", "\\;")
        .replace(",", "\\,")
        .replace("\n", "\\n")
    )


def ics_fold(line: str) -> str:
    out, cur = [], ""
    for ch in line:
        if len((cur + ch).encode()) > 74:
            out.append(cur)
            cur = " " + ch
        else:
            cur += ch
    return "\r\n".join(out + [cur])


def write_ics(story: Story, out: Path) -> None:
    def stamp(at: datetime) -> str:
        return at.strftime("%Y%m%dT%H%M%SZ")

    me = story.people[story.me]
    lines = [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//Datalib examples//Pride and Prejudice//EN",
        "CALSCALE:GREGORIAN",
        "X-WR-CALNAME:Elizabeth",
    ]
    for b in story.of_kind("event"):
        end = b.get("end")
        end = end.astimezone(UTC) if end else b.at + timedelta(hours=2)
        lines += [
            "BEGIN:VEVENT",
            f"UID:{b.get('id', made_uuid('event', b.need('title')))}@longbourn.example",
            f"DTSTAMP:{stamp(b.at - timedelta(days=b.get('planned_days_before', 7)))}",
            f"SUMMARY:{ics_escape(b.need('title'))}",
            f"DTSTART:{stamp(b.at)}",
            f"DTEND:{stamp(end)}",
        ]
        place = story.spot(b)
        if place:
            lines.append(f"LOCATION:{ics_escape(place.name)}")
            lines.append(f"GEO:{place.lat:.6f};{place.lon:.6f}")
        if b.get("notes"):
            lines.append(f"DESCRIPTION:{ics_escape(b.get('notes'))}")
        organizer = story.people[b.get("organizer", me.id)]
        lines.append(f"ORGANIZER;CN={organizer.name}:mailto:{organizer.email_on(b.at)}")
        answers = [(pid, "ACCEPTED") for pid in b.get("attendees", [])]
        answers += [(pid, "DECLINED") for pid in b.get("declined", [])]
        for pid, answer in answers:
            p = story.people[pid]
            lines.append(
                f"ATTENDEE;CN={p.name};PARTSTAT={answer}:mailto:{p.email_on(b.at)}"
            )
        lines.append("END:VEVENT")
    lines.append("END:VCALENDAR")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\r\n".join(ics_fold(line) for line in lines) + "\r\n")


# ── Texts with Jane: a Messages chat.db ─────────────────────────────


def write_chat_db(story: Story, out: Path) -> None:
    beats = story.of_kind("imessage")
    chats = [c for c in story.chats.values() if c.source == "imessage"]
    me = story.people[story.me]
    others = sorted(
        {pid for c in chats for pid in c.members if pid != me.id},
        key=lambda pid: story.people[pid].tel or "",
    )
    handle_of = {pid: i + 1 for i, pid in enumerate(others)}
    chat_of = {c.id: i + 1 for i, c in enumerate(chats)}
    t0 = beats[0].at if beats else story.now
    guid: dict[int, str] = {}
    messages = []
    for rowid, b in enumerate(beats, start=1):
        sender = b.need("from")
        chat = story.chats[b.need("chat")]
        guid[rowid] = made_uuid("imessage", str(rowid))
        from_me = sender == me.id
        messages.append(
            (
                rowid,
                chat_of[chat.id],
                0 if from_me else handle_of[sender],
                1 if from_me else 0,
                int((b.at - t0) / timedelta(minutes=1)),
                None,
                textwrap.dedent(b.need("text")).strip(),
                None,
                None,
                None,
            )
        )
    content = make_apple_messages_db.ChatDb(
        account=f"E:{me.first_email}",
        t0=int((t0 - APPLE) / timedelta(microseconds=1)) * 1000,
        handles=[(handle_of[pid], story.people[pid].tel) for pid in others],
        chats=[
            (
                chat_of[c.id],
                f"iMessage;-;{story.people[c.members[1]].tel}"
                if len(c.members) == 2
                else f"iMessage;+;chat{made_uuid('chat', c.id)[:12]}",
                story.people[c.members[1]].tel
                if len(c.members) == 2
                else f"chat{made_uuid('chat', c.id)[:12]}",
                c.name if len(c.members) > 2 else None,
                45 if len(c.members) == 2 else 43,
            )
            for c in chats
        ],
        chat_handles=[
            (chat_of[c.id], handle_of[pid])
            for c in chats
            for pid in c.members
            if pid != me.id
        ],
        guid=guid,
        messages=messages,
    )
    out.parent.mkdir(parents=True, exist_ok=True)
    make_apple_messages_db.main(str(out), content)


# ── Photographs: a Photos library ───────────────────────────────────


FACES = Path(__file__).parent / "images" / "faces.toml"


def face_in(b: Beat, img: Image, pid: str) -> tuple[float, float, float]:
    """Where `pid`'s face is in a photograph (`images/faces.toml`). A
    placeholder has no one in it, so any place does."""
    if not img.drawn.exists():
        return 0.5, 0.5, 0.1
    measured = tomllib.loads(FACES.read_text()).get(img.id, {})
    if measured.get("drawn") != read_drawn()[img.id] or pid not in measured:
        raise SystemExit(
            f"{b.where}: images/faces.toml does not say where `{pid}`'s face is in "
            f"{img.id}.jpg as it was drawn on {read_drawn()[img.id]}"
        )
    x, y, size = measured[pid]
    return x, y, size


def write_photos(story: Story, bundle: Path) -> None:
    beats = story.of_kind("photo")
    people = sorted({pid for b in beats for pid in b.get("people", [])})
    person_pk = {pid: 81 + i for i, pid in enumerate(people)}
    albums_named = sorted({b.get("album") for b in beats if b.get("album")})
    album_pk = {name: 60 + i for i, name in enumerate(albums_named)}
    assets, captions, faces, album_assets, pictures = [], [], [], [], {}
    for pk, b in enumerate(beats, start=1):
        img = story.image(b.need("image"), b.where)
        place = story.spot(b)
        asset_uuid = made_uuid("photo", img.id)
        assets.append(
            (
                pk,
                asset_uuid,
                1 if b.get("favorite") else 0,
                img.width,
                img.height,
                (b.at - APPLE).total_seconds(),
                place.lat if place else -180.0,
                place.lon if place else -180.0,
                f"IMG_{1811 + pk:04d}.jpeg",
                b.need("title"),
            )
        )
        if b.get("caption"):
            captions.append((200 + pk, pk, textwrap.dedent(b.get("caption")).strip()))
        for i, pid in enumerate(b.get("people", [])):
            x, y, size = face_in(b, img, pid)
            faces.append(
                (
                    1000 + pk * 10 + i,
                    pk,
                    person_pk[pid],
                    x,
                    # Photos measures from the bottom.
                    1 - y,
                    size,
                    made_uuid("face", img.id, pid),
                )
            )
        if b.get("album"):
            album_assets.append((album_pk[b.get("album")], pk, 1024 * pk))
        pictures[pk] = str(img.file)
    lib = make_apple_photos_library.Library(
        t0=(story.now - APPLE).total_seconds(),
        assets=assets,
        pictures=pictures,
        default_zone=("GMT", 0),
        captions=captions,
        people=[
            (
                person_pk[pid],
                story.people[pid].known_as,
                story.people[pid].name,
                made_uuid("person", pid),
            )
            for pid in people
        ],
        albums=[(50, made_uuid("album", "top"), 3999, None, None)]
        + [(album_pk[n], made_uuid("album", n), 2, 50, n) for n in albums_named],
        album_assets=album_assets,
        faces=faces,
        primary_keys=[
            (1, "AdditionalAssetAttributes", 100 + len(assets)),
            (3, "Asset", len(assets)),
            (23, "DetectedFace", max((f[0] for f in faces), default=0)),
            (32, "GenericAlbum", max(album_pk.values(), default=50)),
        ],
    )
    make_apple_photos_library.main(str(bundle / "database" / "Photos.sqlite"), lib)


# ── The family's WhatsApp: the spec whatsapp-make-fixture encrypts ──


def location_message(story: Story, b: Beat) -> dict:
    """A place sent in a chat (`share`), or, with `live_to`, a live
    location that started there and stopped at `live_to`. WhatsApp keeps
    no text with either."""
    place = story.places[b.need("share")]
    location = {
        "latitude": place.lat,
        "longitude": place.lon,
        "place_name": place.name,
    }
    if b.get("live_to"):
        end = story.places[b.get("live_to")]
        location = {
            "latitude": place.lat,
            "longitude": place.lon,
            "live_location_final_latitude": end.lat,
            "live_location_final_longitude": end.lon,
        }
    if b.get("text") or b.get("image"):
        raise SystemExit(f"{b.where}: a shared place carries no `text` or `image`")
    return {
        "message_type": 16 if b.get("live_to") else 5,
        "text_data": None,
        "location": location,
    }


def whatsapp_spec(story: Story) -> tuple[dict, dict[str, Path]]:
    """The spec, and each media file's path under `Media/` with the
    picture it is, which `whatsapp-make-fixture` writes as filler and
    `build_library.py` then replaces."""
    me = story.people[story.me]
    chats = [c for c in story.chats.values() if c.source == "whatsapp"]
    members = sorted({pid for c in chats for pid in c.members})
    jid_rows = {pid: i + 1 for i, pid in enumerate(members)}
    jids = [
        {
            "id": jid_rows[pid],
            "raw_string": jid(story.people[pid]),
            "user": jid(story.people[pid]).split("@")[0],
            "server": "s.whatsapp.net",
        }
        for pid in members
    ]
    chat_rows = []
    chat_id = {}
    for i, c in enumerate(chats):
        chat_id[c.id] = 100 + i
        if len(c.members) > 2:
            row = len(jids) + 1
            group = f"{made_uuid('group', c.id)[:8].lower()}@g.us"
            jids.append(
                {
                    "id": row,
                    "raw_string": group,
                    "user": group.split("@")[0],
                    "server": "g.us",
                }
            )
            chat_rows.append(
                {"id": 100 + i, "jid_row_id": row, "subject": c.name, "group_type": 1}
            )
        else:
            other = next(pid for pid in c.members if pid != me.id)
            chat_rows.append(
                {
                    "id": 100 + i,
                    "jid_row_id": jid_rows[other],
                    "subject": None,
                    "group_type": 0,
                }
            )
    messages, reactions, media_files, pictures = [], [], [], {}
    last_in: dict[str, int] = {}
    for b in story.of_kind("whatsapp"):
        sender = b.need("from")
        if b.get("reaction"):
            # A reaction is on the chat's last message before it.
            reactions.append(
                {
                    "parent_message_id": last_in[b.need("chat")],
                    "from_me": 1 if sender == me.id else 0,
                    "sender_jid_row_id": jid_rows[sender],
                    "reaction": b.get("reaction"),
                    "timestamp": ms(b.at),
                    "key_id": f"PPR{len(reactions) + 1:04d}",
                }
            )
            continue
        n = len(messages) + 1
        last_in[b.need("chat")] = n
        m = {
            "id": n,
            "chat_row_id": chat_id[b.need("chat")],
            "from_me": 1 if sender == me.id else 0,
            "key_id": f"PP{n:05d}",
            "sender_jid_row_id": jid_rows[sender],
            "timestamp": ms(b.at),
            "message_type": 0,
            "text_data": textwrap.dedent(b.get("text", "")).strip() or None,
        }
        if b.get("share"):
            m.update(location_message(story, b))
        if b.get("image"):
            img = story.image(b.get("image"), b.where)
            rel = f"WhatsApp Images/{img.id}.jpg"
            size = img.file.stat().st_size
            m["message_type"] = 1
            m["media"] = {
                "mime_type": "image/jpeg",
                "file_path": f"Media/{rel}",
                "file_size": size,
                "width": img.width,
                "height": img.height,
            }
            media_files.append({"relative_path": rel, "size_bytes": size})
            pictures[rel] = img.file
        messages.append(m)
    spec = {
        "root_key_hex": "0" * 64,
        "iv_hex": "0" * 32,
        "backup_dir_name": "WhatsApp",
        "self_jid": jid(me),
        "jids": jids,
        "jid_map": [],
        "lid_display_names": [],
        "chats": chat_rows,
        "messages": messages,
        "reactions": reactions,
        "media_files": media_files,
        "wa_contacts": [
            {
                "jid": jid(story.people[pid]),
                "display_name": story.people[pid].name,
                "given_name": story.people[pid].given,
                "family_name": story.people[pid].family,
                "wa_name": story.people[pid].whatsapp_name,
            }
            for pid in members
            if pid != me.id
        ],
    }
    return spec, pictures


# ── Her walks: the spec the Garmin synthesizer answers ──────────────

ACTIVITY_TYPES = {"walking": 9, "hiking": 3, "other": 4}


def garmin_spec(story: Story) -> dict:
    me = story.people[story.me]
    walks = story.of_kind("walk")
    days = story.of_kind("day")
    first = min(b.at for b in walks + days)
    activities = []
    for n, b in enumerate(walks, start=1):
        kind = b.get("type", "walking")
        km = float(b.need("km"))
        seconds = float(b.need("minutes")) * 60
        aid = 18110000000 + n
        listing = {
            "activityId": aid,
            "activityName": b.need("name"),
            "startTimeLocal": b.at.strftime("%Y-%m-%d %H:%M:%S"),
            "startTimeGMT": b.at.strftime("%Y-%m-%d %H:%M:%S"),
            "activityType": {"typeId": ACTIVITY_TYPES[kind], "typeKey": kind},
            "distance": km * 1000,
            "duration": seconds,
            "averageHR": float(b.need("avg_hr")),
            "maxHR": float(b.need("max_hr")),
            "calories": round(seconds / 60 * 4.2),
            "deviceId": 1813012801,
        }
        if b.get("description"):
            listing["description"] = textwrap.dedent(b.get("description")).strip()
        place = story.spot(b)
        if place:
            listing["startLatitude"] = place.lat
            listing["startLongitude"] = place.lon
            listing["locationName"] = place.name
        activities.append(
            {
                "listing": listing,
                "detail": {
                    "activityId": aid,
                    "activityName": b.need("name"),
                    "summaryDTO": {
                        "distance": km * 1000,
                        "duration": seconds,
                        "averageHR": float(b.need("avg_hr")),
                    },
                    "activityTypeDTO": {"typeKey": kind},
                },
                "no_file": True,
            }
        )
    daily: dict[str, dict] = {"daily_summary": {}}
    weigh_ins: list[dict] = []
    for b in days:
        d = b.at.strftime("%Y-%m-%d")
        # The story's clock is +00:00, so a day starts at the same wall
        # time in GMT and locally; the render dates a day by the pair.
        start = f"{d}T00:00:00.0"
        daily["daily_summary"][d] = {
            "userProfileId": 1813,
            "calendarDate": d,
            "totalSteps": b.need("steps"),
            "restingHeartRate": b.get("resting_hr", 62),
            "maxHeartRate": b.get("max_hr", 120),
            "averageStressLevel": b.get("stress", 25),
            "wellnessStartTimeGmt": start,
            "wellnessStartTimeLocal": start,
        }
        if b.get("weight"):
            grams = float(b.get("weight")) * 1000
            weigh_ins.append(
                {
                    "samplePk": 18130000000 + len(weigh_ins),
                    "calendarDate": d,
                    "weight": grams,
                    "timestampGMT": millis(b.at.replace(hour=7, minute=30)),
                    "date": millis(b.at.replace(hour=7, minute=30)),
                    "sourceType": "MANUAL",
                    "weightDelta": grams - weigh_ins[-1]["weight"]
                    if weigh_ins
                    else None,
                }
            )
    return {
        "since": first.strftime("%Y-%m-%d"),
        "today": story.now.strftime("%Y-%m-%d"),
        "social_profile": {
            "id": 1813,
            "profileId": 1813,
            "garminGUID": made_uuid("garmin", me.id).lower(),
            "displayName": "elizabeth.bennet",
            "fullName": me.name,
            "userName": "lizzybennet",
            "location": "Longbourn, Hertfordshire",
            "primaryActivity": "walking",
            "favoriteActivityTypes": ["walking", "hiking"],
        },
        "user_settings": {"id": 1813, "userData": {"measurementSystem": "metric"}},
        "devices": [
            {
                "deviceId": 1813012801,
                "productDisplayName": "Pocket pedometer",
                "displayName": "Pocket pedometer",
                "serialNumber": "LB-1811",
                "primary": True,
            }
        ],
        "daily": daily,
        "weigh_ins": weigh_ins,
        "activities": activities,
        "items": garmin_items(walks, days, activities),
    }


def millis(at: datetime) -> int:
    return int(at.timestamp() * 1000)


def garmin_items(walks: list[Beat], days: list[Beat], activities: list[dict]) -> dict:
    """The records and badges Garmin would have given her walks: the most
    steps in a day, the fastest 5 km of a walk at least that long, a
    badge for her first hike and one for her tenth walk."""
    most = max(days, key=lambda b: b.need("steps"))
    day_start = millis(most.at.replace(hour=0, minute=0))
    records = [
        {
            "id": 18130001,
            "typeId": 12,
            "value": float(most.need("steps")),
            "prStartTimeGmt": day_start,
            "prStartTimeLocal": day_start,
        }
    ]
    long_enough = [
        (b, a) for b, a in zip(walks, activities) if float(b.need("km")) >= 5
    ]
    if long_enough:
        b, a = min(
            long_enough,
            key=lambda w: float(w[0].need("minutes")) / float(w[0].need("km")),
        )
        records.append(
            {
                "id": 18130002,
                "typeId": 3,
                "value": round(float(b.need("minutes")) * 60 * 5 / float(b.need("km"))),
                "activityType": b.get("type", "walking"),
                "activityId": a["listing"]["activityId"],
                "prStartTimeGmt": millis(b.at),
                "prStartTimeLocal": millis(b.at),
            }
        )
    badges = []
    hikes = [b for b in walks if b.get("type") == "hiking"]
    if hikes:
        badges.append(("First Hike", hikes[0]))
    if len(walks) >= 10:
        badges.append(("Ten Walks", walks[9]))
    return {
        "personal_records": records,
        "badges": [
            {
                "badgeId": 1813 + n,
                "badgeUuid": f"lb{1813 + n}",
                "badgeName": name,
                "badgeEarnedDate": b.at.strftime("%Y-%m-%dT%H:%M:%S.0"),
            }
            for n, (name, b) in enumerate(badges)
        ],
    }


# ── Google Maps: a Google Takeout folder ────────────────────────────


def maps_cid(place: Place) -> int:
    """Google's number for a place, the same in every link to it."""
    return int(made_uuid("maps", place.id).replace("-", "")[:15], 16)


def maps_place_url(place: Place, name: str = "") -> str:
    at = f"{name.replace(' ', '+')}/data=!4m2!3m1!1s0x0:{maps_cid(place):#x}"
    return f"https://www.google.com/maps/place/{at}"


def maps_feature(b: Beat, place: Place, url: str, **more) -> dict:
    return {
        "geometry": {"coordinates": [place.lon, place.lat], "type": "Point"},
        "properties": {
            "date": b.at.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "google_maps_url": url,
            "location": {
                "address": place.name,
                "country_code": "GB",
                "name": place.name.split(",")[0],
            },
            **more,
        },
        "type": "Feature",
    }


def maps_answer(question: str, answer: int | str) -> dict:
    key = "rating" if isinstance(answer, int) else "text_answer"
    return {"question": question, key: answer}


def write_google_maps(story: Story, out: Path) -> None:
    """`<out>/Maps (your places)/` and `<out>/Saved/`, as Takeout leaves
    them: a list's CSV names its places and nothing of where they are."""

    def collection(features: list[dict]) -> str:
        return json.dumps(
            {"features": features, "type": "FeatureCollection"},
            indent=2,
            ensure_ascii=False,
        )

    reviews, starred = [], []
    for b in story.of_kind("review"):
        place = story.places[b.need("place")]
        more = {
            "five_star_rating_published": b.need("stars"),
            "review_text_published": " ".join(b.need("text").split()),
        }
        if b.get("answers"):
            more["questions"] = [maps_answer(q, a) for q, a in b.get("answers")]
        reviews.append(maps_feature(b, place, maps_place_url(place), **more))
    for b in story.of_kind("starred"):
        place = story.places[b.need("place")]
        url = f"http://maps.google.com/?cid={maps_cid(place)}"
        starred.append(maps_feature(b, place, url))

    maps, saved = out / "Maps (your places)", out / "Saved"
    maps.mkdir(parents=True)
    saved.mkdir()
    (maps / "Reviews.json").write_text(collection(reviews))
    (maps / "Saved Places.json").write_text(collection(starred))
    for places in story.place_lists:
        with (saved / f"{places.name}.csv").open("w", newline="") as f:
            lines = csv.writer(f)
            if places.about:
                lines.writerows([[places.about], []])
            lines.writerow(["Title", "Note", "URL", "Tags", "Comment"])
            for place_id, note in places.places:
                place = story.places[place_id]
                name = place.name.split(",")[0]
                url = maps_place_url(place, name)
                lines.writerow([name, note or "", url, "", ""])


def write_all(story: Story, out: Path) -> dict[str, Path]:
    """Every source's files under `out`, by the source they are for."""
    paths = {
        "letters": out / "letters" / "Elizabeth.mbox",
        "address_book": out / "address_book",
        "calendar": out / "calendar" / "Elizabeth.ics",
        "texts": out / "texts" / "chat.db",
        "photos": out / "photos" / "Elizabeth.photoslibrary",
        "whatsapp": out / "whatsapp.json",
        "walks": out / "garmin.json",
        "tracks": out / "tracks" / "GPS tracks",
        "drive": out / "drive" / "drive.json",
        "places": out / "places" / "Takeout",
        "pictures": out / "pictures" / NOTE_TITLE,
        "novel": out / "novel" / "Pride and Prejudice",
    }
    write_mbox(story, paths["letters"])
    write_vcards(story, paths["address_book"])
    write_ics(story, paths["calendar"])
    write_chat_db(story, paths["texts"])
    write_photos(story, paths["photos"])
    spec, pictures = whatsapp_spec(story)
    paths["whatsapp"].write_text(json.dumps(spec, indent=1, ensure_ascii=False))
    (out / "whatsapp_pictures.json").write_text(
        json.dumps({rel: str(p) for rel, p in pictures.items()}, indent=1)
    )
    garmin = garmin_spec(story)
    paths["walks"].write_text(json.dumps(garmin, indent=1, ensure_ascii=False))
    write_tracks(
        story,
        [a["listing"]["activityId"] for a in garmin["activities"]],
        paths["tracks"],
    )
    drive_spec, drive_pictures = drive.spec(story)
    paths["drive"].parent.mkdir(parents=True)
    paths["drive"].write_text(json.dumps(drive_spec, indent=1, ensure_ascii=False))
    for name, image_id in drive_pictures.items():
        (paths["drive"].parent / name).write_bytes(
            story.images[image_id].file.read_bytes()
        )
    write_google_maps(story, paths["places"])
    write_pictures_note(story, paths["pictures"])
    write_novel(story, paths["novel"])
    return paths


NOTE_TITLE = "How the pictures were made"


def picture_caption(story: Story, image_id: str) -> tuple[str, str]:
    """A picture's heading in the note, and where in the library it is."""
    if image_id.startswith("portrait_"):
        seed = int(image_id.removeprefix("portrait_"))
        faces = [
            p.name
            for p in story.people.values()
            if p.in_portrait is not None
            and portrait_id(p.portrait_seed or story.portrait_seeds[0]) == image_id
        ]
        who = " and ".join(
            [", ".join(faces[:-1]), faces[-1]] if len(faces) > 1 else faces
        )
        faces_are = "The faces of {} are" if len(faces) > 1 else "The face of {} is"
        return (
            f"The family's photograph, seed {seed}",
            f"{faces_are.format(who)} cut out of it.",
        )
    if image_id.startswith("avatar_"):
        person = story.people[image_id.removeprefix("avatar_")]
        return (
            person.name,
            f"{person.name}'s face in the address book, and in every picture {person.name} is in.",
        )
    b = next((b for b in story.beats if b.get("image") == image_id), None)
    if b is None:
        found = drive.picture_in(image_id)
        if found is None:
            raise SystemExit(f"images.toml `{image_id}`: no beat and no Doc shows it")
        title, doc = found
        return title, f"In “{doc}”, in Elizabeth's Google Drive."
    day = f"{b.at.day} {b.at:%B %Y}"
    if b.kind == "photo":
        return b.need("title"), f"In Elizabeth's photographs, {day}."
    sender = story.people[b.need("from")].name
    if b.kind == "email":
        return b.need("image_name").removesuffix(
            ".jpg"
        ), f"Attached to a letter from {sender}, {day}."
    return f"From {sender}, {day}", f"Sent by {sender} on WhatsApp, {day}."


def write_pictures_note(story: Story, out: Path) -> None:
    """`<out>/<NOTE_TITLE>.md`, every picture beside it under `pictures/`:
    each face and scene with the whole prompt it is drawn from, and the
    model, seed and day it was drawn once `make_images.py` has drawn it."""
    wanted, made, when = plan(story), read_made(), read_drawn()
    (out / "pictures").mkdir(parents=True)
    lines = [
        "---",
        "id: how-the-pictures-were-made",
        "---",
        f"# {NOTE_TITLE}",
        "",
        textwrap.fill(
            "No picture in this library is a photograph. Each was drawn by a machine, "
            f"{MODEL}, from the words under it. First came a photograph of the family, "
            "from what Jane Austen says of each of them; then every face: the family's cut "
            "out of that photograph, so they share one look, and everyone else's from "
            "Austen's words alone; then every scene, given the faces of the people in it, "
            "so a person looks the same in every picture.",
            78,
        ),
    ]

    def section(image_id: str) -> list[str]:
        title, where = picture_caption(story, image_id)
        w = wanted[image_id]
        (out / "pictures" / f"{image_id}.jpg").write_bytes(
            story.images[image_id].file.read_bytes()
        )
        dated = []
        if made.get(image_id) == w:
            dated = [f"date:: {when[image_id].isoformat()}", ""]
            drawn = f"Drawn by {w['model']}, seed {w['seed']}"
            refs = w.get("references", [])
            if refs and refs[0].startswith("portrait_"):
                drawn += ", from the family's photograph"
            elif refs:
                names = [story.people[f.removeprefix("avatar_")].name for f in refs]
                drawn += f", from the faces of {', '.join(names)}"
            drawn += "."
        else:
            drawn = f"Not drawn yet: the picture is a placeholder until `make_images.py` draws it with {w['model']}."
        return [
            "",
            f"### {title} ^{image_id.replace('_', '-')}",
            "",
            *dated,
            f"![{title}](pictures/{image_id}.jpg)",
            "",
            where,
            drawn,
            "",
            *[f"> {line}".rstrip() for line in w["prompt"].splitlines()],
        ]

    for heading, prefix in (
        ("The family", "portrait_"),
        ("Faces", "avatar_"),
        ("Scenes", ""),
    ):
        lines += ["", f"## {heading}"]
        for image_id in wanted:
            if image_id.startswith(prefix) and (
                prefix or not image_id.startswith(("portrait_", "avatar_"))
            ):
                lines += section(image_id)
    (out / f"{NOTE_TITLE}.md").write_text("\n".join(lines) + "\n")


def _beat_count(story: Story) -> str:
    counts: dict[str, int] = {}
    for b in story.beats:
        counts[b.kind] = counts.get(b.kind, 0) + 1
    return ", ".join(f"{n} {k}" for k, n in sorted(counts.items()))


if __name__ == "__main__":
    s = load()
    write_all(s, Path(sys.argv[1]))
    print(f"wrote {_beat_count(s)}", file=sys.stderr)
