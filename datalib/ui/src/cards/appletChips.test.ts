import { describe, expect, it, vi } from "vitest";
import { withChips } from "./appletChips";
import { people } from "./contacts";
import type { CardCtx, CardRender } from "./types";

function mount(render: CardRender) {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = host.attachShadow({ mode: "open" });
  const open = vi.fn(() => {});
  const ctx = { host: { open } } as unknown as CardCtx;
  const teardown = withChips(render)(root, ctx);
  return { root, open, teardown };
}

/// The photo card's Taken date was plain text: an applet's card cannot
/// draw a chip, so the app draws the `<time>` it writes, even one written
/// after its fetch lands.
describe("withChips", () => {
  it("draws a date an applet's card writes later as a chip that opens its day", async () => {
    let write = () => {};
    const { root, open, teardown } = mount((r) => {
      write = () => {
        const t = document.createElement("time");
        t.setAttribute("datetime", "2369-04-14T12:05:00+01:00");
        t.textContent = "2369-04-14T12:05:00+01:00";
        r.appendChild(t);
      };
      return () => {};
    });
    write();
    await vi.waitFor(() => expect(root.querySelector("time.chip")).not.toBeNull());

    const chip = root.querySelector<HTMLElement>("time.chip")!;
    chip.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, composed: true }));
    expect(open).toHaveBeenCalledTimes(1);
    expect(String((open.mock.calls[0] as unknown[])[0])).toMatch(/^searchView\(/);
    teardown();
  });

  /// A face tag in the photo card was a name that only searched for itself.
  it("draws a link to a handle as that person's chip, named for your contact", async () => {
    const handle = "apple_photos:c1d2e3f4-0081-4000-8000-000000000081";
    const ask = vi.spyOn(people, "ask").mockResolvedValue();
    const get = vi.spyOn(people, "get").mockReturnValue({
      mine: [{ key: "c1", names: ["Captain Picard"], handles: [{ handle, raw: handle }] }],
      sourceContacts: [],
    } as unknown as ReturnType<typeof people.get>);
    const { root, open, teardown } = mount((r) => {
      r.innerHTML =
        `<a id="face" href="datalib:handle/apple_photos/C1D2E3F4-0081-4000-8000-000000000081">Jean-Luc</a>` +
        `<a id="page" href="https://enterprise.org/">Ship</a>`;
      return () => {};
    });
    const face = root.querySelector<HTMLElement>("#face")!;
    await vi.waitFor(() => expect(face.textContent).toContain("Captain Picard"));
    expect(face.dataset.handle).toBe(handle);
    expect(root.querySelector("#page")!.className).toBe("");

    const click = new MouseEvent("click", { bubbles: true, composed: true, cancelable: true });
    face.dispatchEvent(click);
    expect(click.defaultPrevented).toBe(true);
    const around = vi.fn();
    document.body.addEventListener("contextmenu", around);
    face.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, composed: true }));
    await vi.waitFor(() => expect(root.textContent).toContain("Everything with Captain Picard"));
    expect(around, "only the chip's own menu opens").not.toHaveBeenCalled();
    document.body.removeEventListener("contextmenu", around);
    face.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, composed: true }));
    expect(String((open.mock.calls[0] as unknown[])[0])).toContain(handle);
    teardown();
    ask.mockRestore();
    get.mockRestore();
  });

  it("leaves a time it cannot read as written", () => {
    const { root, teardown } = mount((r) => {
      const t = document.createElement("time");
      t.setAttribute("datetime", "sometime");
      t.textContent = "sometime";
      r.appendChild(t);
      return () => {};
    });
    expect(root.querySelector("time")!.textContent).toBe("sometime");
    teardown();
  });
});
