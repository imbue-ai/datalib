import { flushPromises, mount } from "@vue/test-utils";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { Suggestion } from "./suggestions";
import type { CardCtx } from "./types";

vi.mock("@/live", async (actual) => ({
  ...(await actual<typeof import("@/live")>()),
  subscribeLive: () => () => {},
}));

import ContactsCard from "./ContactsCard.ce.vue";

function suggestion(subject: string, name: string): Suggestion {
  return {
    subject,
    contact_id: subject.slice("contact:".length),
    name,
    new_contact: true,
    handles: [`email:${name.toLowerCase()}@enterprise.test`],
    held: [],
    agents: ["claude"],
    runs: [],
    reasons: [],
    confidence: 0.9,
  };
}

const ctx = {
  setTitle: () => {},
  setHelp: () => {},
  host: { open: () => {} },
} as unknown as CardCtx;

describe("ContactsCard", () => {
  afterEach(() => vi.unstubAllGlobals());

  /** The suggestions were read only once the index had counted what every
   *  contact wrote. While it was busy for 20 seconds, a suggestion the
   *  person had said Yes to stayed on screen as if nothing was saved. */
  it("takes an answered suggestion off the list while the index is still counting", async () => {
    let waiting = [suggestion("contact:c-riker", "Riker"), suggestion("contact:c-worf", "Worf")];
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200 });
      if (url.endsWith("/people/contacts")) return new Promise<Response>(() => {});
      if (url.endsWith("/people")) {
        return json({ people: {}, same_digits: {}, pages: {}, full_numbers: {} });
      }
      if (url.endsWith("/resolve")) return json({ resolved: {} });
      if (url.endsWith("/contacts")) return json({ columns: [], rows: [] });
      if (url.endsWith("datalib_contacts/suggestions")) return json({ suggestions: waiting });
      if (url.endsWith("datalib_annotations/suggestions")) return json({ suggestions: [] });
      if (url.endsWith("/review/confirm")) {
        const { subjects } = JSON.parse(init?.body as string) as { subjects: string[] };
        waiting = waiting.filter((s) => !subjects.includes(s.subject));
        return json({ confirmed: subjects.length });
      }
      throw new Error(`no answer for ${url}`);
    });
    const card = mount(ContactsCard, { props: { ctx }, global: { stubs: { TableGrid: true } } });
    const press = async (text: string) => {
      const button = card.findAll("button").find((b) => b.text() === text);
      expect(button, `a button saying ${text}`).toBeDefined();
      await button!.trigger("click");
      await flushPromises();
    };
    await vi.waitFor(() => expect(card.text()).toContain("suggests 2 changes"));
    await press("See them");
    expect(card.findAll(".suggestions-list > li")).toHaveLength(2);

    await press("Yes");
    await vi.waitFor(() => expect(card.findAll(".suggestions-list > li")).toHaveLength(1));
    expect(card.find(".suggestions-list").text()).toContain("Worf");
    card.unmount();
  });
});
