// The chip resolver asked `/api/entities` again on every `manage.rows`
// frame, about once a second during a sync: 59–62 requests a minute from
// one page.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { LiveHandlers, RootEvent } from "@/live";

const handlers: LiveHandlers[] = [];
vi.mock("@/live", async (actual) => ({
  ...(await actual<typeof import("@/live")>()),
  subscribeLive: (h: LiveHandlers) => {
    handlers.push(h);
    return () => {};
  },
}));
vi.mock("@/toasts", () => ({ pushToast: () => {} }));

const { entities, REVALIDATE_EVERY_MS } = await import("./entities");

const URI = "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76";
const rowsMoved: RootEvent = { kind: "table_changed", table: "manage.rows" };

function frame(e: RootEvent) {
  for (const h of handlers) h.root?.(e);
}

describe("the chip resolver's live refetch", () => {
  const fetch = vi.fn(async (_url: string) =>
    Response.json({
      entities: { [URI]: { label: "Slack", icon: null, detail: null, status: { key: "running" } } },
    }),
  );
  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal("fetch", fetch);
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  /** The questions about chips, not the count of the problems on them. */
  const asks = () => fetch.mock.calls.filter(([url]) => url === "/api/entities").length;

  it("asks once per window however many manage.rows frames come, and once after", async () => {
    const asked = entities.ask([URI]);
    await vi.advanceTimersByTimeAsync(0);
    await asked;
    expect(asks()).toBe(1);

    for (let i = 0; i < 10; i++) {
      frame(rowsMoved);
      await vi.advanceTimersByTimeAsync(300);
    }
    expect(asks()).toBe(2);

    await vi.advanceTimersByTimeAsync(REVALIDATE_EVERY_MS);
    expect(asks()).toBe(3);
    await vi.advanceTimersByTimeAsync(REVALIDATE_EVERY_MS * 3);
    expect(asks()).toBe(3);

    frame({ kind: "config_changed" });
    await vi.advanceTimersByTimeAsync(0);
    expect(asks()).toBe(4);
  });
});
