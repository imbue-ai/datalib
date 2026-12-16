"""Elizabeth's Google Drive, from `drive.toml`, as the spec `datalib-step
synthesize google_drive` reads: each file's listing entry, its native
JSON as the Docs or Sheets API answers it, its comments and revisions,
and the folders, shortcuts and pictures around them."""

from __future__ import annotations

import re
import tomllib
from datetime import datetime
from pathlib import Path

from story import Person, Story

HERE = Path(__file__).parent
ROOT_ID = "0APrideMyDrive"
DOC_MIME = "application/vnd.google-apps.document"
SHEET_MIME = "application/vnd.google-apps.spreadsheet"
MONEY = {"type": "CURRENCY", "pattern": '"£"#,##0;-"£"#,##0'}

INLINE = re.compile(
    r"\*\*(?P<bold>.+?)\*\*|~~(?P<strike>.+?)~~|\*(?P<italic>.+?)\*"
    r"|\[(?P<text>[^\]]+)\]\((?P<url>[^)]+)\)|@(?P<person>[a-z_]+)"
)
CELL_REF = re.compile(r"\b([A-Z])(\d+)\b")


def stamp(at: datetime) -> str:
    return at.strftime("%Y-%m-%dT%H:%M:%S.000Z")


def file_id(kind: str, key: str) -> str:
    return "1PP" + kind.capitalize() + "".join(w.capitalize() for w in key.split("_"))


def user(story: Story, pid: str) -> dict:
    p = story.people[pid]
    return {
        "kind": "drive#user",
        "displayName": p.name,
        "me": pid == story.me,
        "permissionId": pid,
        "emailAddress": p.first_email,
    }


class DocWriter:
    """A Doc body from drive.toml's little Markdown, as the Docs API's
    `body.content`, with the lists, people and pictures it names."""

    def __init__(self, story: Story, images: dict[str, str]):
        self.story = story
        self.images = images
        self.content: list[dict] = [{"sectionBreak": {"sectionStyle": {}}}]
        self.inline_objects: dict[str, dict] = {}
        self.people = 0
        self.headings = 0

    def runs(self, text: str) -> list[dict]:
        out, at = [], 0
        for m in INLINE.finditer(text):
            if m.start() > at:
                out.append(self.run(text[at : m.start()]))
            if m["person"]:
                person: Person = self.story.people[m["person"]]
                self.people += 1
                out.append(
                    {
                        "person": {
                            "personId": f"kix.p{self.people}",
                            "personProperties": {
                                "name": person.name,
                                "email": person.first_email,
                            },
                        }
                    }
                )
            elif m["url"]:
                out.append(self.run(m["text"], link={"url": m["url"]}))
            else:
                style = next(k for k in ("bold", "strike", "italic") if m[k])
                key = "strikethrough" if style == "strike" else style
                out.append(self.run(m[style], **{key: True}))
            at = m.end()
        if at < len(text):
            out.append(self.run(text[at:]))
        return out

    @staticmethod
    def run(content: str, **style) -> dict:
        return {"textRun": {"content": content, "textStyle": style}}

    def paragraph(
        self, text: str, named: str = "NORMAL_TEXT", bullet: dict | None = None
    ) -> dict:
        elements = self.runs(text) + [self.run("\n")]
        p = {"elements": elements, "paragraphStyle": {"namedStyleType": named}}
        if named == "TITLE" or named.startswith("HEADING_"):
            # Docs gives every heading an id of its own, kept through edits
            # to its text; the render keys the heading's row by it.
            self.headings += 1
            p["paragraphStyle"]["headingId"] = f"h.pp{self.headings}"
        if bullet:
            p["bullet"] = bullet
        return {"paragraph": p}

    def picture(self, title: str, image: str) -> dict:
        object_id = f"kix.{image}"
        uri = f"https://docs.google.com/docs-images-rt/pp-{image}"
        self.images[uri] = f"{image}.jpg"
        self.inline_objects[object_id] = {
            "objectId": object_id,
            "inlineObjectProperties": {
                "embeddedObject": {
                    "title": title,
                    "imageProperties": {"contentUri": uri},
                }
            },
        }
        return {
            "paragraph": {
                "elements": [
                    {"inlineObjectElement": {"inlineObjectId": object_id}},
                    self.run("\n"),
                ],
                "paragraphStyle": {"namedStyleType": "NORMAL_TEXT"},
            }
        }

    def table(self, rows: list[list[str]]) -> dict:
        def cell(text: str) -> dict:
            return {"content": [self.paragraph(text)]}

        return {
            "table": {
                "rows": len(rows),
                "columns": len(rows[0]),
                "tableRows": [{"tableCells": [cell(c) for c in r]} for r in rows],
            }
        }

    def write(self, body: str) -> None:
        blocks = re.split(r"\n\s*\n", body.strip())
        for block in blocks:
            lines = block.splitlines()
            first = lines[0]
            if m := re.fullmatch(r"(#+) (.*)", first):
                level = len(m[1])
                named = "TITLE" if level == 1 else f"HEADING_{level}"
                self.content.append(self.paragraph(m[2], named))
            elif m := re.fullmatch(r"!\[(.*)\]\((\w+)\)", first):
                self.content.append(self.picture(m[1], m[2]))
            elif first.startswith("|"):
                rows = [
                    [c.strip() for c in ln.strip().strip("|").split("|")]
                    for ln in lines
                ]
                self.content.append(self.table(rows))
            elif re.match(r"\s*(- |\d+\. )", first):
                self.items(lines)
            else:
                self.content.append(
                    self.paragraph(" ".join(ln.strip() for ln in lines))
                )

    def items(self, lines: list[str]) -> None:
        items: list[list] = []
        for ln in lines:
            if m := re.match(r"( *)(- |\d+\. )(.*)", ln):
                list_id = "kix.bullets" if m[2] == "- " else "kix.numbers"
                items.append([len(m[1]) // 2, list_id, m[3]])
            else:
                items[-1][2] += " " + ln.strip()
        for level, list_id, text in items:
            bullet = {"listId": list_id}
            if level:
                bullet["nestingLevel"] = level
            self.content.append(self.paragraph(text, bullet=bullet))


LISTS = {
    "kix.bullets": {
        "listProperties": {
            "nestingLevels": [{"glyphSymbol": "●"}, {"glyphSymbol": "○"}]
        }
    },
    "kix.numbers": {"listProperties": {"nestingLevels": [{"glyphType": "DECIMAL"}]}},
}


def column(letter: str) -> int:
    return ord(letter) - ord("A")


class Grid:
    """A tab's cells with every formula worked out, as a spreadsheet
    would show them."""

    def __init__(self, rows: list[list]):
        self.rows = rows
        self.values: dict[tuple[int, int], float | str] = {}

    def value(self, r: int, c: int) -> float | str:
        if (r, c) not in self.values:
            raw = self.rows[r][c] if c < len(self.rows[r]) else ""
            self.values[(r, c)] = (
                self.formula(raw[1:])
                if isinstance(raw, str) and raw.startswith("=")
                else raw
            )
        return self.values[(r, c)]

    def number(self, r: int, c: int) -> float:
        v = self.value(r, c)
        return 0 if v == "" else float(v)

    def formula(self, text: str) -> float:
        def total(m: re.Match) -> str:
            (c1, r1), (c2, r2) = ((column(a[0]), int(a[1:]) - 1) for a in (m[1], m[2]))
            return repr(
                sum(
                    self.number(r, c)
                    for r in range(r1, r2 + 1)
                    for c in range(c1, c2 + 1)
                )
            )

        text = re.sub(r"SUM\(([A-Z]\d+):([A-Z]\d+)\)", total, text)
        text = CELL_REF.sub(
            lambda m: repr(self.number(int(m[2]) - 1, column(m[1]))), text
        )
        if not re.fullmatch(r"[\d.+\-*/() ]+", text):
            raise SystemExit(f"drive.toml: a formula this file cannot work out: {text}")
        # Only digits and arithmetic are left, checked above.
        return eval(text)


def money(v: float) -> str:
    return f"-£{-v:,.0f}" if v < 0 else f"£{v:,.0f}"


def cell(raw, value, is_money: bool, header: bool) -> dict:
    if raw == "":
        return {}
    if isinstance(raw, str) and raw.startswith("="):
        entered = {"formulaValue": raw}
    elif isinstance(raw, str):
        entered = {"stringValue": raw}
    else:
        entered = {"numberValue": raw}
    if isinstance(value, str):
        effective, shown = {"stringValue": value}, value
    else:
        effective = {"numberValue": value}
        shown = money(value) if is_money else f"{value:g}"
    fmt: dict = {}
    if is_money and not isinstance(value, str):
        fmt["numberFormat"] = MONEY
    if header:
        fmt["textFormat"] = {"bold": True}
    out = {
        "userEnteredValue": entered,
        "effectiveValue": effective,
        "formattedValue": shown,
    }
    if fmt:
        out["userEnteredFormat"] = fmt
        out["effectiveFormat"] = fmt
    return out


def sheet_native(f: dict) -> dict:
    sid = file_id("sheet", f["id"])
    sheets = []
    for index, tab in enumerate(f["tab"]):
        grid = Grid(tab["rows"])
        money_cols = set(tab.get("money", []))
        rows = []
        for r, row in enumerate(tab["rows"]):
            values = [
                cell(raw, grid.value(r, c), c in money_cols and r > 0, r == 0)
                for c, raw in enumerate(row)
            ]
            rows.append({"values": values})
        sheets.append(
            {
                "properties": {
                    "sheetId": index,
                    "title": tab["title"],
                    "index": index,
                    "sheetType": "GRID",
                    "gridProperties": {
                        "rowCount": 1000,
                        "columnCount": 26,
                        "frozenRowCount": 1,
                    },
                },
                "data": [{"rowData": rows}],
            }
        )
    return {
        "spreadsheetId": sid,
        "properties": {
            "title": f["name"],
            "locale": "en_GB",
            "autoRecalc": "ON_CHANGE",
            "timeZone": "Europe/London",
        },
        "sheets": sheets,
        "spreadsheetUrl": f"https://docs.google.com/spreadsheets/d/{sid}/edit",
    }


def doc_native(story: Story, f: dict, images: dict[str, str]) -> dict:
    writer = DocWriter(story, images)
    writer.write(f["body"])
    tab = {
        "body": {"content": writer.content},
        "lists": LISTS,
        "inlineObjects": writer.inline_objects,
    }
    return {
        "documentId": file_id("doc", f["id"]),
        "title": f["name"],
        "revisionId": f"ALm-{f['id']}-{len(f['revisions'])}",
        "suggestionsViewMode": "SUGGESTIONS_INLINE",
        "tabs": [
            {
                "tabProperties": {"tabId": "t.0", "title": "Tab 1", "index": 0},
                "documentTab": tab,
            }
        ],
    }


def comments(story: Story, fid: str, f: dict) -> list[dict]:
    out = []
    for n, c in enumerate(f.get("comment", []), 1):
        cid = f"AAAA{fid}c{n}"
        replies = [
            {
                "kind": "drive#reply",
                "id": f"{cid}r{m}",
                "content": r["text"],
                "author": user(story, r["by"]) | {"kind": "drive#user"},
                "createdTime": stamp(r["at"]),
                "modifiedTime": stamp(r["at"]),
                "deleted": False,
            }
            for m, r in enumerate(c.get("reply", []), 1)
        ]
        resolved = c.get("resolved", False)
        modified = max([c["at"]] + [r["at"] for r in c.get("reply", [])])
        comment = {
            "kind": "drive#comment",
            "id": cid,
            "content": c["text"],
            "author": user(story, c["by"]),
            "createdTime": stamp(c["at"]),
            "modifiedTime": stamp(modified),
            "resolved": resolved,
            "deleted": False,
            "replies": replies,
        }
        if "on" in c:
            comment["anchor"] = f"kix.anchor{n}"
            comment["quotedFileContent"] = {"mimeType": "text/html", "value": c["on"]}
        out.append(comment)
    return out


def check(story: Story, f: dict, folders: set[str]) -> None:
    named = [f["owner"], f["edited_by"], *f.get("shared_with", [])]
    named += [by for by, _ in f["revisions"]]
    for c in f.get("comment", []):
        named += [c["by"], *(r["by"] for r in c.get("reply", []))]
    named += re.findall(r"@([a-z_]+)", f.get("body", ""))
    unknown = sorted(set(named) - set(story.people))
    if unknown:
        raise SystemExit(f"drive.toml {f['id']}: no person is {', '.join(unknown)}")
    for key in ("folder", "shortcut_in"):
        if key in f and f[key] not in folders:
            raise SystemExit(f"drive.toml {f['id']}: no folder is {f[key]}")
    for image in re.findall(r"!\[.*\]\((\w+)\)", f.get("body", "")):
        if image not in story.images:
            raise SystemExit(f"drive.toml {f['id']}: no picture is {image}")


def picture_in(image_id: str) -> tuple[str, str] | None:
    """The picture's title and the name of the Doc that shows it, if one
    does."""
    drive = tomllib.loads((HERE / "drive.toml").read_text())
    for f in drive.get("doc", []):
        if m := re.search(rf"!\[(.*)\]\({image_id}\)", f["body"]):
            return m[1], f["name"]
    return None


def spec(story: Story) -> tuple[dict, dict[str, str]]:
    """The spec, and each picture it names: the file name the spec
    expects beside it → the image id in `story.images`."""
    drive = tomllib.loads((HERE / "drive.toml").read_text())
    folders = {d["id"]: file_id("folder", d["id"]) for d in drive.get("folder", [])}
    images: dict[str, str] = {}
    files, shortcuts = [], []
    for kind, mime in (("doc", DOC_MIME), ("sheet", SHEET_MIME)):
        for f in drive.get(kind, []):
            check(story, f, set(folders))
            fid = file_id(kind, f["id"])
            mine = f["owner"] == story.me
            entry = {
                "kind": "drive#file",
                "id": fid,
                "name": f["name"],
                "mimeType": mime,
                "version": str(3 * len(f["revisions"])),
                "createdTime": stamp(f["created"]),
                "modifiedTime": stamp(f["modified"]),
                "ownedByMe": mine,
                "owners": [user(story, f["owner"])],
                "lastModifyingUser": user(story, f["edited_by"]),
                "capabilities": {
                    "canEdit": mine,
                    "canComment": True,
                    "canReadRevisions": mine,
                },
                "webViewLink": (
                    f"https://docs.google.com/{'document' if kind == 'doc' else 'spreadsheets'}"
                    f"/d/{fid}/edit"
                ),
                "trashed": False,
            }
            if mine:
                entry["parents"] = [folders[f["folder"]] if "folder" in f else ROOT_ID]
            else:
                entry["sharedWithMeTime"] = stamp(f["modified"])
            if "shortcut_in" in f:
                shortcuts.append(
                    {
                        "id": file_id("shortcut", f["id"]),
                        "name": f["name"],
                        "parents": [folders[f["shortcut_in"]]],
                        "shortcutDetails": {"targetId": fid, "targetMimeType": mime},
                    }
                )
            native = doc_native(story, f, images) if kind == "doc" else sheet_native(f)
            files.append(
                {
                    "entry": entry,
                    "native": native,
                    "comments": comments(story, f["id"], f),
                    "revisions": [
                        {
                            "kind": "drive#revision",
                            "id": str(n),
                            "modifiedTime": stamp(at),
                            "lastModifyingUser": user(story, by),
                        }
                        for n, (by, at) in enumerate(f["revisions"], 1)
                    ],
                    "images": {
                        uri: name for uri, name in images.items() if uri in str(native)
                    },
                }
            )
    out = {
        "root": {"id": ROOT_ID, "name": "My Drive"},
        "folders": [
            {"id": fid, "name": d["name"], "parents": [ROOT_ID]}
            for d, fid in zip(drive.get("folder", []), folders.values())
        ],
        "drives": [],
        "shortcuts": shortcuts,
        "files": files,
    }
    return out, {name: name.removesuffix(".jpg") for name in images.values()}
