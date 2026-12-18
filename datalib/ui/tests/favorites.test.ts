import { describe, expect, it } from "vitest";
import type { LibraryChild } from "@/api";
import { favoriteLink } from "@/views/favorites";

const LINK = "4400edde-50bb-4c45-966a-499e074b1e73";
const BRIDGE = "datalib:node/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";
const entry = (uuid: string, label: string, target?: string): LibraryChild => ({
  name: `datalib:node/${uuid}`,
  label,
  has_children: false,
  home: true,
  ...(target ? { target } : {}),
});

describe("favorites as links under Bookmarks", () => {
  it("★ is the link that names what is shown", () => {
    expect(favoriteLink([entry(LINK, "bridge", BRIDGE)], BRIDGE)).toBe(LINK);
    expect(
      favoriteLink(
        [entry(LINK, "bridge", BRIDGE)],
        "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76",
      ),
    ).toBeNull();
  });
});
