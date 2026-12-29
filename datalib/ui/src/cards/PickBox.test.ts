import { mount } from "@vue/test-utils";
import { describe, expect, it } from "vitest";

import PickBox from "./PickBox.ce.vue";

const CONTACT = { id: "contact:c-1", label: "Seven of Nine" };
const NEW = { id: "new", label: "New contact “Seven of Nine”" };

function box(props: Partial<InstanceType<typeof PickBox>["$props"]> = {}) {
  return mount(PickBox, {
    props: {
      label: "Which contact?",
      query: "Seven of Nine",
      options: [CONTACT, NEW],
      ready: true,
      ...props,
    },
  });
}

describe("PickBox", () => {
  it("picks the first on Enter, and the arrows move what Enter picks", async () => {
    const b = box();
    const input = b.get("input");
    await input.trigger("keydown", { key: "Enter" });
    await input.trigger("keydown", { key: "ArrowDown" });
    await input.trigger("keydown", { key: "Enter" });
    expect(b.emitted("pick")).toEqual([["contact:c-1"], ["new"]]);
  });

  /** Typing a name and pressing Enter at once would pick from the list for
   *  what was typed before. */
  it("waits for the answer to what was typed before an Enter picks", async () => {
    const b = box({ options: [NEW], ready: false });
    await b.get("input").trigger("keydown", { key: "Enter" });
    expect(b.emitted("pick")).toBeUndefined();
    await b.setProps({ options: [CONTACT, NEW], ready: true });
    expect(b.emitted("pick")).toEqual([["contact:c-1"]]);
  });

  it("picks nothing while it is disabled", async () => {
    const b = box({ disabled: true });
    await b.get("input").trigger("keydown", { key: "Enter" });
    await b.get("[role=option]").trigger("click");
    expect(b.emitted("pick")).toBeUndefined();
  });

  it("closes on Escape", async () => {
    const b = box();
    await b.get("input").trigger("keydown", { key: "Escape" });
    expect(b.emitted("close")).toHaveLength(1);
  });
});
