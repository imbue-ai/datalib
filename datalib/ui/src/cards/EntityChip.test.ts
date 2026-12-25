// A chip for a group known only by its config id, as the person card, the
// time-series card and the upgrade's pass rows draw one: it becomes the
// group's node chip once `/api/entities` names the node.

import { mount, flushPromises } from "@vue/test-utils";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@/live", async (actual) => ({
  ...(await actual<typeof import("@/live")>()),
  subscribeLive: () => () => {},
}));
vi.mock("@/toasts", () => ({ pushToast: () => {} }));
vi.mock("./problems", async (actual) => ({
  ...(await actual<typeof import("./problems")>()),
  followProblems: () => {},
}));

const { default: EntityChip } = await import("./EntityChip.ce.vue");

const NODE = "datalib:node/named-00000000-0000-8000-8000-000000000001";

describe("EntityChip by a group's id", () => {
  afterEach(() => vi.unstubAllGlobals());

  /** The source card's group chip, drawn this way, never named its node
   *  in the e2e suite; this pins the by-id path on its own. */
  it("draws the group's node chip once the server names its node", async () => {
    const fetch = vi.fn(async (_url: string, init: { body: string }) => {
      expect(JSON.parse(init.body)).toEqual({ groups: ["named"], steps: [] });
      return Response.json({
        entities: {},
        groups: {
          named: {
            label: "Named PDFs",
            icon: "pdf",
            detail: "PDF",
            status: { key: "succeeded", label: "Succeeded", at: null, detail: null },
            row: { kind: "group", id: "named", node: NODE },
          },
        },
        steps: {},
      });
    });
    vi.stubGlobal("fetch", fetch);
    const chip = mount(EntityChip, {
      props: { entry: { kind: "group", id: "named" }, shown: "named", openCard: () => {} },
    });
    await vi.waitFor(async () => {
      await flushPromises();
      expect(chip.find("a.chip").attributes("data-entity")).toBe(NODE);
    });
    expect(chip.find("a.chip").text()).toContain("Named PDFs");
    expect(fetch).toHaveBeenCalledTimes(1);
    chip.unmount();
  });
});
