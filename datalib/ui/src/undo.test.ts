import { beforeEach, describe, expect, it, vi } from "vitest";
import { dismissToast, toasts } from "./toasts";
import { asksToUndo, offerUndo, undoLast } from "./undo";

beforeEach(() => {
  while (undoLast());
  for (const t of [...toasts]) dismissToast(t.id);
});

describe("undoing", () => {
  it("takes back the last thing first, each once", async () => {
    const undone: string[] = [];
    offerUndo("Filed a", async () => void undone.push("a"));
    offerUndo("Filed b", async () => void undone.push("b"));
    expect([undoLast(), undoLast(), undoLast()]).toEqual([true, true, false]);
    await vi.waitFor(() => expect(undone).toEqual(["b", "a"]));
  });

  /** Two drops on one label read the same; the second lost its button. */
  it("offers a button for a change that reads like the one before it", () => {
    offerUndo("Filed 2 things", async () => {});
    offerUndo("Filed 2 things", async () => {});
    const offered = toasts.filter((t) => t.action);
    expect(offered, "only the latest").toHaveLength(1);
  });

  it("undoes the change its button is on", async () => {
    const undone: string[] = [];
    offerUndo("Filed a", async () => void undone.push("a"));
    toasts.find((t) => t.action)!.action!.run();
    await vi.waitFor(() => expect(undone).toEqual(["a"]));
    expect(undoLast()).toBe(false);
  });

  it("leaves ⌘Z to a box being typed in", () => {
    const box = document.createElement("input");
    document.body.append(box);
    const asked: boolean[] = [];
    window.addEventListener("keydown", (e) => asked.push(asksToUndo(e)));
    const z = { key: "z", metaKey: true, bubbles: true, composed: true };
    box.dispatchEvent(new KeyboardEvent("keydown", z));
    document.body.dispatchEvent(new KeyboardEvent("keydown", z));
    document.body.dispatchEvent(new KeyboardEvent("keydown", { ...z, shiftKey: true }));
    expect(asked).toEqual([false, true, false]);
  });
});
