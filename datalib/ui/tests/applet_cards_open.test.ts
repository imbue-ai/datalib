import { afterEach, describe, expect, it, vi } from "vitest";

import type { CardCtx, CardRender, HostCommands } from "../src/cards/types";

/// The photos and Slack cards are modules their applet serves, so nothing
/// typechecks them against the host they run in. These click what each
/// card opens a card from, on a host with exactly the commands there are.

const component = (applet: string) =>
  decodeURIComponent(
    new URL(`../../backend/applets/src/${applet}/component.js`, import.meta.url).pathname,
  );

type Factory = (appletId: string, uuid?: string) => CardRender;

/// Mounts the card with each route answered by `answers`, and returns its
/// root with what it has asked the host to open.
async function mount(applet: string, answers: Record<string, unknown>, args: string[]) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: string) => {
      const { pathname } = new URL(input, location.href);
      return new Response(JSON.stringify(answers[pathname]), { status: 200 });
    }),
  );
  const opened: string[] = [];
  const host: HostCommands = {
    open: (source) => void opened.push(source),
    hrefFor: (source) => source,
    feeds: () => false,
    keepSelection: () => {},
    selectionKept: () => null,
    setSource: () => {},
    close: () => {},
    setState: () => {},
  };
  const at = document.createElement("div");
  document.body.append(at);
  const root = at.attachShadow({ mode: "open" });
  const factory: Factory = (await import(/* @vite-ignore */ component(applet))).default;
  const [id, ...rest] = args;
  factory(id, ...rest)(root, { initialState: "", setTitle: () => {}, host } as unknown as CardCtx);
  return { root, opened };
}

async function click(root: ShadowRoot, selector: string): Promise<void> {
  const found = await vi.waitFor(() => {
    const el = root.querySelector<HTMLElement>(selector);
    expect(el, selector).not.toBeNull();
    return el!;
  });
  found.click();
}

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.replaceChildren();
});

describe("an applet's card opens others through the host", () => {
  it("a photo in the contact sheet opens its document", async () => {
    const { root, opened } = await mount(
      "photos",
      { "/applet/photos/photos": { photos: [{ uuid: "abc-1", title: "Bridge" }] } },
      ["photos"],
    );
    await click(root, ".ph-tile");
    expect(opened).toEqual(['documentView("abc-1")']);
  });

  it("a photo's keyword opens a search", async () => {
    const photo = {
      file_name: "a.jpg",
      people: [],
      albums: [],
      keywords: [["Ship", "warp core"]],
      place: {},
      h3: [],
      exposure: {},
    };
    const { root, opened } = await mount("photos", { "/applet/photos/photo/abc-1": { photo } }, [
      "photos",
      "abc-1",
    ]);
    await click(root, ".ph-chip");
    expect(opened).toHaveLength(1);
    expect(opened[0]).toMatch(/^searchView\(.*warp core/);
  });

  it("a Slack thread opens its document", async () => {
    const { root, opened } = await mount(
      "slack",
      {
        "/applet/slack/channels": { channels: [{ name: "bridge", threads: 1, messages: 2 }] },
        "/applet/slack/channel": {
          channel: "bridge",
          threads: [{ document_uuid: "abc-2", text: "Engage", replies: 1 }],
        },
      },
      ["slack"],
    );
    await click(root, ".sv-chan");
    await click(root, ".sv-replies");
    expect(opened).toEqual(['documentView("abc-2")']);
  });
});
