import { describe, expect, it } from "vitest";
import {
  parseAnnotation,
  parseApplet,
  parseContact,
  parseFile,
  parseHandle,
  parseNode,
  writeAnnotation,
  writeApplet,
  writeContact,
  writeHandle,
  parsePhoto,
  splitLibrary,
  titleSlug,
  uuidAtEnd,
  withLibrary,
  writeFile,
  writeNode,
  writePhoto,
} from "../src/uri";
import fixtures from "./uri-fixtures.json";

/// The cases the Rust `datalib_uri` crate reads and writes too.
/// A `title` is what the link was written with; Rust reads such a link
/// and writes none.
type Fixture = {
  name: string;
  link: string;
  title?: string;
  photo?: string;
  node?: string;
  applet?: string;
  contact?: string;
  annotation?: string;
  file?: string;
  handle?: string;
  library?: string;
};

describe("datalib names", () => {
  for (const f of fixtures as Fixture[]) {
    const split = splitLibrary(f.link);
    const name = split?.name ?? "";
    it(`reads ${f.name} as a photo or not`, () => {
      expect(parsePhoto(name)).toEqual(f.photo ?? null);
    });
    it(`reads ${f.name} as a node or not`, () => {
      expect(parseNode(name)).toEqual(f.node ?? null);
    });
    const inLibrary = (written: string) => (f.library ? withLibrary(written, f.library) : written);
    it(`reads ${f.name} as an applet or not`, () => {
      expect(parseApplet(name)).toEqual(f.applet ?? null);
    });
    it(`reads ${f.name} as a contact, a handle, or neither`, () => {
      expect(parseContact(name)).toEqual(f.contact ?? null);
      expect(parseAnnotation(name)).toEqual(f.annotation ?? null);
      expect(parseHandle(name)).toEqual(f.handle ?? null);
    });
    it(`reads ${f.name} as a file or not`, () => {
      expect(parseFile(name)).toEqual(f.file ?? null);
    });
    for (const [id, write] of [
      [f.applet, writeApplet],
      [f.contact, writeContact],
      [f.annotation, writeAnnotation],
      [f.handle, writeHandle],
      [f.file, writeFile],
    ] as const) {
      if (id) {
        it(`writes ${f.name}`, () => {
          expect(inLibrary(write(id) ?? "")).toBe(f.link);
        });
      }
    }
    if (f.photo || f.node || f.applet || f.contact || f.annotation || f.file || f.handle) {
      it(`reads ${f.name}'s library`, () => {
        expect(split?.library ?? null).toEqual(f.library ?? null);
      });
    }
    if (f.photo) {
      const photo = f.photo;
      it(`writes ${f.name}`, () => {
        expect(inLibrary(writePhoto(photo))).toBe(f.link);
      });
    }
    if (f.node) {
      const node = f.node;
      it(`writes ${f.name}`, () => {
        expect(inLibrary(writeNode(node, f.title))).toBe(f.link);
      });
    }
  }

  /// A reader that has not split the library off refuses the link
  /// rather than reading the library's uuid as the node's.
  it("a name reader refuses a link that carries a library", () => {
    expect(parseNode(withLibrary(writeNode(PAGE, "Ten Forward"), LIB))).toBeNull();
    expect(parseNode(withLibrary(writeNode(PAGE), LIB))).toBeNull();
  });

  /// A Slack member's link has a query of its own, which is not a
  /// library, and a link another app opens carries none.
  it("a handle's link carries no library", () => {
    const slack = "slack://user?team=T1701D&id=U0RIKER";
    expect(withLibrary(slack, LIB)).toBe(slack);
    expect(splitLibrary(slack)).toEqual({ name: slack, library: null });
  });
});

/// The same cases as `datalib_uuid_text`'s
/// `a_uuid_is_found_at_the_end_of_a_slug_or_a_link`, so the search field
/// reads an `at:` or `under:` value as the search does.
describe("uuidAtEnd", () => {
  const ID = "1701d000-abcd-4e00-a000-0000000000ef";
  it.each([
    ID,
    "1701d000abcd4e00a0000000000000ef",
    "Shift-Roster-1701d000abcd4e00a0000000000000ef",
    "picard-jean-luc-1701d000-abcd-4e00-a000-0000000000ef",
    "https://www.notion.so/ws/Away-Team-1701d000abcd4e00a0000000000000ef?pvs=4",
    "https://www.notion.so/1701d000abcd4e00a0000000000000ef#h1",
    "https://claude.ai/chat/1701d000-abcd-4e00-a000-0000000000ef/",
    " 1701D000ABCD4E00A0000000000000EF ",
    "datalib:node/Ten-Forward-1701d000-abcd-4e00-a000-0000000000ef?library=9b1d0000-0000-4000-8000-0000000000aa",
  ])("reads %s", (word) => {
    expect(uuidAtEnd(word)).toBe(ID);
  });
  it.each([
    "plain-name",
    "short",
    "xxx1701d000-abcd-4e00-a000-0000000000ef",
    "deadbeef1701d000abcd4e00a0000000000000ef",
    "https://www.notion.so/ws/Away-Team",
  ])("finds none in %s", (word) => {
    expect(uuidAtEnd(word)).toBeNull();
  });
});

const PAGE = "00000000-0000-8000-a000-000000000001";
const LIB = "9b1d0000-0000-4000-8000-0000000000aa";

describe("titleSlug", () => {
  /// A long title stops at a whole word, and one long word is cut.
  it("keeps a slug short", () => {
    const long = "Captain's log stardate 41153 point 7 our destination is planet Deneb IV";
    expect(titleSlug(long)).toBe("Captain-s-log-stardate-41153-point-7-our-destination-is");
    expect(titleSlug("x".repeat(80))).toBe("x".repeat(60));
    expect(titleSlug("")).toBe("");
  });
});
