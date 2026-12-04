import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("./telemetry", () => ({ track: vi.fn() }));

import { dismissToast, heldErrors, holdErrors, pushToast, toasts } from "./toasts";

afterEach(() => {
  holdErrors(false);
  for (const t of [...toasts]) dismissToast(t.id);
});

describe("holding errors during an upgrade", () => {
  /** An upgrade's refused reads painted a stack of sticky toasts, one per
   *  Library node and search, over a library the line under the toolbar
   *  already said was being updated. */
  it("keeps an error out of the toasts, once per message", () => {
    holdErrors(true);
    expect(pushToast("index refused")).toBeNull();
    pushToast("index refused");
    pushToast("tree refused");
    expect(toasts).toHaveLength(0);
    expect([...heldErrors]).toEqual(["index refused", "tree refused"]);
  });

  it("still shows what is not an error", () => {
    holdErrors(true);
    pushToast("copied", "info");
    expect(toasts.map((t) => t.message)).toEqual(["copied"]);
  });

  /** The cards' first reads fail before the page learns an upgrade runs. */
  it("takes in the error toasts already showing", () => {
    pushToast("raised before the config came back");
    pushToast("saved", "info");
    holdErrors(true);
    expect(toasts.map((t) => t.message)).toEqual(["saved"]);
    expect([...heldErrors]).toEqual(["raised before the config came back"]);
  });

  it("toasts again, and forgets what it held, once the upgrade is over", () => {
    holdErrors(true);
    pushToast("index refused");
    holdErrors(false);
    expect(heldErrors).toHaveLength(0);
    pushToast("a real failure");
    expect(toasts.map((t) => t.message)).toEqual(["a real failure"]);
  });
});
