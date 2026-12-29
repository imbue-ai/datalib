import { flushPromises, mount } from "@vue/test-utils";
import { afterEach, describe, expect, it, vi } from "vitest";

import { fetchSearch, type LibraryChild, type SearchRow } from "@/api";
import type { CardCtx } from "./types";

vi.mock("@/live", async (actual) => ({
  ...(await actual<typeof import("@/live")>()),
  subscribeLive: () => () => {},
}));

const CHAT = "0b75b842-ba60-88dd-b090-baf44d88db59";
const JANE = "tel:+447700900102";
const ROW = {
  uuid: "6c8f2f43-1d3c-4a5e-9b5e-0d3f6a1b2c3d",
  document_uuid: CHAT,
  is_document: false,
  name: null,
  above: [{ uuid: CHAT, name: "+447700900102", kind: "Messages Chat", search_key: null }],
  kind: "Messages Message",
  source: "Messages",
  source_id: "texts",
  author: "Me",
  snippet: "In the carriage.",
  touched_at: null,
};

vi.mock("@/api", async (actual) => ({
  ...(await actual<typeof import("@/api")>()),
  fetchSearch: vi.fn(async () => ({ rows: [ROW], total: 1, next_offset: null, at: null })),
  fetchLibraryNodes: vi.fn(
    async (names: string[]) =>
      new Map(
        names.map((name): [string, LibraryChild] => [
          name,
          {
            name,
            label: "+447700900102",
            has_children: true,
            people: [{ handle: JANE, shown: "+447700900102" }],
          },
        ]),
      ),
  ),
}));

import { people } from "./contacts";
import SearchList from "./SearchList.ce.vue";

const ctx = { cardId: "c", cardType: "search", host: { open: () => {} } } as unknown as CardCtx;

const asking = (query: string) => ({
  ctx,
  query,
  active: true,
  sort: null,
  selected: new Set<string>(),
  current: null,
});

describe("SearchList", () => {
  afterEach(() => vi.restoreAllMocks());

  /** A text thread has no name but the number it is with. The thread's own
   *  result was titled by whoever the number is, and a message in it by the
   *  bare number. */
  it("titles a message in an unnamed conversation by who it is with", async () => {
    const jane = { source_id: "datalib_contacts", key: "c-jane", names: ["Jane Bennet"] };
    vi.spyOn(people, "lookup").mockReturnValue({
      mine: [{ ...jane, handles: [{ value: "+447700900102", handle: JANE }] }],
      sourceContacts: [],
    } as unknown as ReturnType<typeof people.lookup>);
    const list = mount(SearchList, {
      props: {
        ctx,
        query: "carriage",
        active: true,
        sort: null,
        selected: new Set<string>(),
        current: null,
      },
    });
    await vi.waitFor(async () => {
      await flushPromises();
      expect(list.get(".sc-title").text()).toContain("Jane Bennet");
    });
    expect(list.get(".sc-title").text()).not.toContain("+44");
    expect(list.get<HTMLElement>(".sc-title a.chip").element.dataset.handle).toBe(JANE);
  });

  /** A row's author line gave the bare number of someone your contacts name. */
  it("names who wrote a message as your contacts do", async () => {
    const jane = { source_id: "datalib_contacts", key: "c-jane", names: ["Jane Bennet"] };
    vi.spyOn(people, "lookup").mockReturnValue({
      mine: [{ ...jane, handles: [{ value: "+447700900102", handle: JANE }] }],
      sourceContacts: [],
    } as unknown as ReturnType<typeof people.lookup>);
    const number = "+447700900102";
    const row = { ...ROW, author: number, author_ref: { id: JANE, label: number } };
    vi.mocked(fetchSearch).mockResolvedValue({
      ...(await fetchSearch("")),
      rows: [row] as unknown as SearchRow[],
      total: 1,
    });
    const list = mount(SearchList, { props: asking("carriage") });
    await vi.waitFor(async () => {
      await flushPromises();
      expect(list.get(".sc-meta").text()).toBe("Messages · Jane Bennet");
    });
    expect(list.get("[data-testid=search-list-count]").text()).toBe("1 result");
  });

  /** A refused search left the last one's rows and count under its own title. */
  it("says the rows are another search's when the one asked for is refused", async () => {
    const answer = await fetchSearch("");
    vi.mocked(fetchSearch).mockImplementation(async (q) =>
      q === "kind:Bogus" ? { ...answer, rows: [], total: 0, refused: ["no such kind"] } : answer,
    );
    const list = mount(SearchList, { props: asking("carriage") });
    const count = () => list.get("[data-testid=search-list-count]").text();
    await vi.waitFor(async () => {
      await flushPromises();
      expect(count()).toBe("1 result");
    });
    expect(list.find(".sc-list--stale").exists()).toBe(false);
    await list.setProps({ query: "kind:Bogus" });
    await vi.waitFor(async () => {
      await flushPromises();
      expect(list.get(".sc-notice").text()).toContain("no such kind");
    });
    expect(list.get(".sc-notice").text()).toContain("from the previous search");
    expect(list.find(".sc-list--stale").exists()).toBe(true);
    expect(count()).toBe("");
  });

  it("marks what was deleted at its source and kept here", async () => {
    const at = "2370-01-01T20:00:00.000000Z";
    const rows = [
      { ...ROW, name: "Kept", deleted_upstream_at_utc: at },
      { ...ROW, uuid: CHAT, name: "There", deleted_upstream_at_utc: null },
    ] as unknown as SearchRow[];
    vi.mocked(fetchSearch).mockResolvedValue({
      ...(await fetchSearch("")),
      rows,
      total: 2,
    });
    const list = mount(SearchList, {
      props: {
        ctx,
        query: "log",
        active: true,
        sort: null,
        selected: new Set<string>(),
        current: null,
      },
    });
    await vi.waitFor(async () => {
      await flushPromises();
      expect(list.findAll(".sc-result")).toHaveLength(2);
    });
    const marked = list.findAll(".sc-result").map((row) => row.classes("is-deleted"));
    expect(marked).toEqual([true, false]);
    const said = list
      .findAll(".sc-meta")
      .map((row) => row.text().includes("deleted at its source"));
    expect(said).toEqual([true, false]);
  });
});
