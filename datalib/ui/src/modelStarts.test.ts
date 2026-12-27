import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { LiveHandlers } from "./live";

let live: LiveHandlers | null = null;
let answer: number | null = null;
vi.mock("./live", async (actual) => ({
  ...(await actual<typeof import("./live")>()),
  subscribeLive: (h: LiveHandlers) => {
    live = h;
    return () => (live = null);
  },
}));
let asks = 0;
vi.mock("./api", () => ({
  fetchModelStarts: async () => {
    asks += 1;
    return { always_slow_ms: answer };
  },
}));

import { slowStartMessage, watchModelStarts } from "./modelStarts";
import { dismissToast, toasts } from "./toasts";

let stop: () => void;
beforeEach(() => {
  answer = null;
  toasts.splice(0);
});
afterEach(() => stop());

const started = () => live!.root!({ kind: "table_changed", table: "model_starts" });

it("says so until the starts are quick again, once and in red", async () => {
  answer = 5_100;
  stop = watchModelStarts();
  await vi.waitFor(() => expect(toasts).toHaveLength(1));
  expect(toasts[0]).toMatchObject({
    level: "error",
    timeoutMs: null,
    message: slowStartMessage(5_100),
  });
  expect(toasts[0].message).toContain("5.1 s");

  answer = null;
  started();
  await vi.waitFor(() => expect(toasts).toHaveLength(0));
});

it("is not raised again by the next slow start once closed", async () => {
  answer = 6_200;
  stop = watchModelStarts();
  await vi.waitFor(() => expect(toasts).toHaveLength(1));
  dismissToast(toasts[0].id);

  answer = 6_300;
  const asked = asks;
  started();
  await vi.waitFor(() => expect(asks).toBe(asked + 1));
  await Promise.resolve();
  expect(toasts).toHaveLength(0);
});
